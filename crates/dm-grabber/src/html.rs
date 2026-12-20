//! Bounded HTML link discovery for the site-grabber prototype.
//!
//! This does not sanitize, save or rewrite HTML. Discovered URLs are untrusted;
//! callers must apply scope, robots, address and budget checks to every request.
use scraper::{Html, Selector};
use std::collections::HashSet;
use url::Url;

/// Hard input bound: the DOM can use substantially more memory than the input.
pub const MAX_HTML_BYTES: usize = 256 * 1024;
pub const MAX_LINKS: usize = 1024;
const MAX_URL_BYTES: usize = 8192;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HtmlError {
    #[error("HTML exceeds the parser input limit")]
    TooLarge,
    #[error("HTML is not UTF-8")]
    Encoding,
    #[error("invalid document URL")]
    InvalidUrl,
}

/// Discover a bounded ordered set of HTTP(S) links. A document's first base
/// element with an href applies to all references, as in HTML. Scope and DNS
/// checks are deliberately the caller's responsibility. This limited preview
/// covers common href/src attributes, not CSS, srcset, scripts or every HTML
/// construct, and therefore is not sufficient for complete offline relinking.
pub fn discover(body: &[u8], document: &Url) -> Result<Vec<Url>, HtmlError> {
    discover_typed(body, document, None)
}

/// Like [`discover`], decoding per the response `Content-Type`
/// charset when declared (C27): Latin-1/Windows-1252 pages decode
/// exactly, everything else lossy-decodes instead of failing the
/// whole crawl on one non-UTF-8 page.
pub fn discover_typed(
    body: &[u8],
    document: &Url,
    content_type: Option<&str>,
) -> Result<Vec<Url>, HtmlError> {
    if body.len() > MAX_HTML_BYTES {
        return Err(HtmlError::TooLarge);
    }
    if !matches!(document.scheme(), "http" | "https")
        || document.host().is_none()
        || !document.username().is_empty()
        || document.password().is_some()
    {
        return Err(HtmlError::InvalidUrl);
    }
    let source = decode_body(body, content_type);
    let html = Html::parse_document(&source);
    let base_selector = Selector::parse("base[href]").expect("static selector");
    let base = html
        .select(&base_selector)
        .next()
        .and_then(|element| element.value().attr("href"))
        .and_then(|href| document.join(href).ok())
        .unwrap_or_else(|| document.clone());
    let selector = Selector::parse("a[href], area[href], link[href], img[src], script[src], iframe[src], source[src], audio[src], video[src], video[poster]").expect("static selector");
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for element in html.select(&selector) {
        let keys: &[&str] = match element.value().name() {
            "a" | "area" | "link" => &["href"],
            "video" => &["src", "poster"],
            _ => &["src"],
        };
        for &key in keys {
            let Some(reference) = element.value().attr(key) else {
                continue;
            };
            if reference.is_empty() || reference.len() > MAX_URL_BYTES {
                continue;
            }
            let Ok(mut target) = base.join(reference) else {
                continue;
            };
            target.set_fragment(None);
            if !matches!(target.scheme(), "http" | "https")
                || target.host().is_none()
                || !target.username().is_empty()
                || target.password().is_some()
                || target.as_str().len() > MAX_URL_BYTES
            {
                continue;
            }
            if seen.insert(target.clone()) {
                links.push(target);
            }
            if links.len() == MAX_LINKS {
                return Ok(links);
            }
        }
    }
    Ok(links)
}

/// Decode a page body for link discovery: declared Latin-1 /
/// Windows-1252 charsets map byte-wise; otherwise lossy UTF-8.
pub fn decode_body(body: &[u8], content_type: Option<&str>) -> String {
    let charset = content_type.and_then(|value| {
        value.split(';').skip(1).find_map(|part| {
            let (key, val) = part.trim().split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| val.trim().trim_matches('"').to_ascii_lowercase())
        })
    });
    match charset.as_deref() {
        Some("iso-8859-1") | Some("latin1") | Some("windows-1252") | Some("cp1252") => {
            body.iter().map(|&b| cp1252_char(b)).collect()
        }
        _ => String::from_utf8_lossy(body).into_owned(),
    }
}

fn cp1252_char(byte: u8) -> char {
    // Windows-1252 0x80..=0x9F printable mappings; undefined slots
    // map to the C1 control of the same value.
    const HIGH: [char; 32] = [
        '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{2c6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}',
        '\u{8f}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}', '\u{2013}',
        '\u{2014}', '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}', '\u{153}', '\u{9d}', '\u{17e}',
        '\u{178}',
    ];
    match byte {
        0x80..=0x9f => HIGH[(byte - 0x80) as usize],
        _ => byte as char,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin1_page_links_discovered() {
        let doc = Url::parse("https://example.com/").unwrap();
        // 0xe9 = é in Latin-1; invalid UTF-8 alone.
        let body = b"<html><body>caf\xe9 <a href=\"/next\">n</a></body></html>";
        let links = discover_typed(body, &doc, Some("text/html; charset=iso-8859-1")).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].as_str(), "https://example.com/next");
        // Even without a declared charset, lossy decode keeps links.
        let links = discover(body, &doc).unwrap();
        assert_eq!(links.len(), 1);
    }
}
