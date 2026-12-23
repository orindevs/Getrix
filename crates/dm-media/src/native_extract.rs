//! Native media extractor for iOS (no yt-dlp / Python on iOS).
//!
//! App Store Guideline 5.2.3 bars saving/downloading media from
//! third-party sources (YouTube, Vimeo, SoundCloud, …) without
//! explicit authorization, and 2.5.2 bars downloading executable
//! code. So the iOS flavor ships no yt-dlp, no Python, no
//! self-update, and this extractor only resolves public-archive
//! pages whose content is public-domain / free-licensed
//! (Archive.org, Wikimedia Commons) via OpenGraph metadata.
//! Direct file links never come here — the engine handles them.
//! Social platforms from the Play allowlist are deliberately NOT
//! enabled on iOS; see the iOS policy document in deliverables.

use std::time::Duration;

use crate::error::MediaError;
use crate::model::{Format, MediaInfo};

/// Hosts the native extractor may resolve on iOS.
pub const IOS_NATIVE_HOSTS: &[&str] = &[
    "archive.org",
    "www.archive.org",
    "commons.wikimedia.org",
    "upload.wikimedia.org",
];

pub fn ios_native_allowed(host: &str) -> bool {
    IOS_NATIVE_HOSTS.contains(&host.to_ascii_lowercase().as_str())
}

fn meta_content(html: &str, property: &str) -> Option<String> {
    // Minimal, dependency-free OpenGraph parser: find
    // <meta property="og:video" content="..."> in either attr order.
    let lower = html.to_ascii_lowercase();
    let needle = property.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(&needle) {
        let start = from + pos;
        let tag_start = lower[..start].rfind('<').unwrap_or(start);
        let tag_end = lower[start..].find('>').map(|e| start + e).unwrap_or(html.len());
        let tag = &html[tag_start..tag_end];
        if let Some(c) = attr_value(tag, "content") {
            if !c.trim().is_empty() {
                return Some(decode_entities(c.trim()));
            }
        }
        from = start + needle.len();
    }
    None
}

fn attr_value(tag: &str, attr: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let pos = lower.find(&format!("{attr}="))?;
    let rest = &tag[pos + attr.len() + 1..];
    let mut chars = rest.chars();
    match chars.next()? {
        q @ ('"' | '\'') => {
            let end = rest[1..].find(q)?;
            Some(rest[1..1 + end].to_owned())
        }
        _ => Some(rest.split_whitespace().next()?.to_owned()),
    }
}

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// Parse OpenGraph metadata into a MediaInfo with one combined
/// format (direct https media URL, downloadable by the engine /
/// Accelerated path without ffmpeg).
pub fn parse_opengraph(html: &str, page_url: &str) -> Result<MediaInfo, MediaError> {
    let media_url = meta_content(html, "og:video:secure_url")
        .or_else(|| meta_content(html, "og:video:url"))
        .or_else(|| meta_content(html, "og:video"))
        .or_else(|| meta_content(html, "og:audio"))
        .or_else(|| meta_content(html, "twitter:player:stream"))
        .ok_or_else(|| {
            MediaError::InvalidSpec(
                "No downloadable media found on this page. Direct file links always work."
                    .into(),
            )
        })?;
    if !media_url.starts_with("https://") {
        return Err(MediaError::InvalidSpec(
            "Only secure (https) media links are supported on iOS.".into(),
        ));
    }
    let ext = media_url
        .split(['?', '#'])
        .next()
        .and_then(|p| p.rsplit('.').next())
        .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(|e| e.to_ascii_lowercase());
    let is_audio = matches!(ext.as_deref(), Some("mp3" | "m4a" | "ogg" | "opus" | "wav"));
    let mut info = MediaInfo {
        title: meta_content(html, "og:title"),
        thumbnail: meta_content(html, "og:image"),
        webpage_url: Some(page_url.to_owned()),
        extractor: Some("native-opengraph".into()),
        ..Default::default()
    };
    info.formats = vec![Format {
        format_id: Some("native".into()),
        ext,
        vcodec: Some(if is_audio { "none" } else { "avc1" }.into()),
        acodec: Some("mp4a".into()),
        protocol: Some("https".into()),
        url: Some(media_url),
        combined: true,
        ..Default::default()
    }];
    Ok(info)
}

/// Fetch the page (bounded) and parse it. iOS entry point.
pub fn probe_native(url: &str, timeout: Duration) -> Result<MediaInfo, MediaError> {
    let host = crate::probe::url_host(url).unwrap_or_default();
    if !ios_native_allowed(&host) {
        return Err(MediaError::InvalidSpec(
            "This site isn't supported in the iOS version. Direct file links and public archive media (Archive.org, Wikimedia Commons) work."
                .into(),
        ));
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .user_agent("Getrix/1.0.4 (iOS)")
        .build()
        .map_err(|e| MediaError::Spawn(e.to_string()))?;
    let resp = client
        .get(url)
        .send()
        .map_err(|e| MediaError::Spawn(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(MediaError::InvalidSpec(format!(
            "Page returned {}. Check the link and try again.",
            resp.status()
        )));
    }
    let text = resp.text().map_err(|e| MediaError::Spawn(e.to_string()))?;
    let bounded = &text[..text.len().min(2 * 1024 * 1024)];
    parse_opengraph(bounded, url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_og_video() {
        let html = r#"<html><head>
          <meta property="og:title" content="Big &amp; Buck">
          <meta property="og:image" content="https://archive.org/img.jpg">
          <meta content="https://archive.org/download/x/movie.mp4" property="og:video">
        </head></html>"#;
        let info = parse_opengraph(html, "https://archive.org/details/x").unwrap();
        assert_eq!(info.title.as_deref(), Some("Big & Buck"));
        assert_eq!(info.formats.len(), 1);
        assert!(info.formats[0].combined);
        assert_eq!(info.formats[0].ext.as_deref(), Some("mp4"));
    }

    #[test]
    fn rejects_missing_and_http() {
        assert!(parse_opengraph("<html></html>", "https://archive.org/x").is_err());
        let html = r#"<meta property="og:video" content="http://archive.org/x.mp4">"#;
        assert!(parse_opengraph(html, "https://archive.org/x").is_err());
    }

    #[test]
    fn host_gate() {
        assert!(ios_native_allowed("archive.org"));
        assert!(ios_native_allowed("commons.wikimedia.org"));
        assert!(!ios_native_allowed("youtube.com"));
        assert!(!ios_native_allowed("tiktok.com"));
        assert!(!ios_native_allowed("vimeo.com"));
    }
}
