//! Link classification for the Add / quick-download sheets.
//!
//! One decision, shared by every surface: only supported media
//! sites (Play allowlist in `play-safe` builds, the full yt-dlp
//! site list otherwise) get the media quality flow. Direct file
//! URLs, unknown links and file-host pages go to the direct
//! download flow (filename/size/save/start) — never a quality
//! picker. File hosts are classified [`LinkKind::Grabber`] so the
//! grabber flow can claim them; this module only classifies, it
//! does not resolve them.
//!
//! The UI mirrors this in `app/ui/src/lib/linkKind.ts` for instant
//! feedback and asks `media_supported` (which answers from here)
//! for hosts it does not know synchronously.

use serde::Serialize;

/// What a pasted/shared link should open as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// Supported media site: probe formats, show real qualities.
    Media,
    /// Direct file / unknown link: filename, size, save, start.
    Direct,
    /// File-host page (MediaFire/Dropbox/Drive/Gofile): direct
    /// flow, resolved by the grabber — never media quality.
    Grabber,
    /// Magnet / .torrent link.
    Torrent,
}

impl LinkKind {
    /// Wire name (`media` / `direct` / `grabber` / `torrent`).
    pub fn as_str(&self) -> &'static str {
        match self {
            LinkKind::Media => "media",
            LinkKind::Direct => "direct",
            LinkKind::Grabber => "grabber",
            LinkKind::Torrent => "torrent",
        }
    }
}

/// File-host page domains (exact host or subdomain). These are in
/// the yt-dlp site list too (Dropbox/Gofile) — classification must
/// check them *before* media support or they would open a quality
/// picker for what is really a file page.
pub const FILE_HOST_HOSTS: &[&str] = &[
    "mediafire.com",
    "dropbox.com",
    "dropboxusercontent.com",
    "drive.google.com",
    "docs.google.com",
    "gofile.io",
];

/// True when `host` is a file-host page host.
pub fn is_file_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    FILE_HOST_HOSTS
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Extensions that make a URL a direct file download regardless of
/// host (a CDN `.mp4` on a media domain is a file, not a page).
pub const DIRECT_EXTENSIONS: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "bz2", "xz", "iso", "img", "dmg", "pkg", "exe", "msi", "apk",
    "aab", "deb", "rpm", "appimage", "pdf", "epub", "mobi", "doc", "docx", "xls", "xlsx", "ppt",
    "pptx", "csv", "txt", "mp3", "flac", "wav", "ogg", "m4a", "mp4", "mkv", "webm", "mov", "avi",
    "jpg", "jpeg", "png", "gif", "webp", "svg", "bin", "dat", "ova", "vmdk", "qcow2",
];

fn url_path(url: &str) -> &str {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let path = rest.split_once('/').map(|(_, p)| p).unwrap_or("");
    path.split(['?', '#']).next().unwrap_or("")
}

/// Classify a pasted/shared link. Order matters: torrent, then
/// file host, then direct-file extension, then supported media
/// site, else direct (unknown links are files until proven media —
/// a live generic-extractor probe must not turn every web page
/// into a quality picker).
pub fn classify_link(url: &str) -> LinkKind {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        return LinkKind::Torrent;
    }
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return LinkKind::Direct;
    }
    let path = url_path(trimmed).to_ascii_lowercase();
    if path.ends_with(".torrent") {
        return LinkKind::Torrent;
    }
    if let Some(host) = crate::probe::url_host(trimmed) {
        if is_file_host(&host) {
            return LinkKind::Grabber;
        }
    }
    if let Some(ext) = path.rsplit('.').next() {
        if path.contains('.') && DIRECT_EXTENSIONS.contains(&ext) {
            return LinkKind::Direct;
        }
    }
    if crate::site_allowlist::is_supported_url(trimmed) {
        return LinkKind::Media;
    }
    LinkKind::Direct
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_order() {
        assert_eq!(classify_link("magnet:?xt=urn:btih:abc"), LinkKind::Torrent);
        assert_eq!(
            classify_link("https://example.com/file.torrent"),
            LinkKind::Torrent
        );
        // File hosts win over the yt-dlp site list (dropbox/gofile
        // are listed there) and over direct extensions.
        for url in [
            "https://www.mediafire.com/file/abc/movie.mp4/file",
            "https://www.dropbox.com/s/abc/movie.mp4?dl=0",
            "https://drive.google.com/file/d/abc/view",
            "https://gofile.io/d/abc123",
        ] {
            assert_eq!(classify_link(url), LinkKind::Grabber, "{url}");
        }
        // Direct files, including on media domains.
        assert_eq!(
            classify_link("https://cdn.example.com/movie.mp4?token=1"),
            LinkKind::Direct
        );
        assert_eq!(
            classify_link("https://www.instagram.com/reel/abc"),
            LinkKind::Media
        );
        // Unknown page: direct, never media quality.
        assert_eq!(
            classify_link("https://some-random-blog.example/post/1"),
            LinkKind::Direct
        );
        assert_eq!(
            classify_link("https://example.com/download?id=42"),
            LinkKind::Direct
        );
    }

    #[test]
    fn play_safe_media_is_allowlist_only() {
        // In play-safe builds a yt-dlp site outside the 32-platform
        // allowlist (Twitch) is a direct link, not media; in full
        // builds it is media. Instagram is media in both.
        #[cfg(feature = "play-safe")]
        assert_eq!(
            classify_link("https://www.twitch.tv/videos/1"),
            LinkKind::Direct
        );
        #[cfg(not(feature = "play-safe"))]
        assert_eq!(
            classify_link("https://www.twitch.tv/videos/1"),
            LinkKind::Media
        );
    }
}
