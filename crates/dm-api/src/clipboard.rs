//! Clipboard URL detection (docs/02 section 7 event
//! `clipboard_url_detected`, docs/03).
//!
//! The detection logic and source trait live here. The platform
//! clipboard reader (arboard in the Tauri app, docs/02 section 2) is
//! wired by the app shell where it owns the event loop; elsewhere
//! [`NullClipboardSource`] reports no text on headless systems.

/// Extracts the first http/https URL from clipboard text.
/// Wrapping quotes/brackets are stripped; trailing sentence
/// punctuation is stripped only when it cannot be part of a signed
/// query/fragment (A33). ftp is not offered (engine cannot fetch it).
pub fn extract_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        if token.len() > 8192 {
            continue;
        }
        let mut t = token
            .trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .trim_start_matches(['(', '[', '{']);
        // Strip unmatched closing brackets / sentence punctuation,
        // interleaved, e.g. `(https://x/f).` — but never strip
        // . : ! ? from a URL with a query/fragment (signed values).
        loop {
            let before = t;
            t = t.trim_end_matches([',', ';']);
            if !t.contains(['?', '#']) {
                t = t.trim_end_matches(['.', ':', '!']);
            }
            if let Some(last) = t.chars().last() {
                let opener = match last {
                    ')' => Some('('),
                    ']' => Some('['),
                    '}' => Some('{'),
                    _ => None,
                };
                if let Some(opener) = opener {
                    if t.matches(last).count() > t.matches(opener).count() {
                        t = &t[..t.len() - last.len_utf8()];
                    }
                }
            }
            if t == before {
                break;
            }
        }
        let lower = t.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            continue;
        }
        if let Ok(parsed) = url::Url::parse(t) {
            if parsed.host().is_some() {
                return Some(t.to_owned());
            }
        }
    }
    None
}

/// Source of clipboard text. Implemented by the app shell.
pub trait ClipboardSource: Send + Sync {
    /// Current clipboard text, if readable.
    fn current_text(&self) -> Option<String>;
}

/// Headless stub: never has clipboard text.
pub struct NullClipboardSource;

impl ClipboardSource for NullClipboardSource {
    fn current_text(&self) -> Option<String> {
        None
    }
}

/// Detects a URL in the current clipboard contents.
pub fn detect_clipboard_url(source: &dyn ClipboardSource) -> Option<String> {
    source.current_text().and_then(|t| extract_url(&t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_query_punctuation_preserved() {
        assert_eq!(
            extract_url("get https://example.com/f?sig=abc. now").as_deref(),
            Some("https://example.com/f?sig=abc.")
        );
        assert_eq!(
            extract_url("(https://example.com/f.zip).").as_deref(),
            Some("https://example.com/f.zip")
        );
        assert_eq!(extract_url("ftp://example.com/f"), None);
        assert_eq!(
            extract_url("see https://example.com/a_(b) end").as_deref(),
            Some("https://example.com/a_(b)")
        );
    }
}
