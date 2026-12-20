//! Categories/rules matching and URL helpers (docs/02 sections 5–6, 8).
//!
//! Pure functions shared by dm-store (rule lookup) and the queue manager
//! (applying site/rule overrides when a download is added).

/// How a rule pattern is matched against a URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternType {
    /// Host equals the pattern or ends with `.` + pattern.
    HostSuffix,
    /// Host contains the pattern as a substring.
    HostContains,
    /// Scheme+host+path contains the pattern as a substring (credentials,
    /// query and fragment are never matched, C34).
    UrlContains,
    /// URL path ends with `.` + pattern (e.g. `zip`, `iso`).
    Extension,
}

impl PatternType {
    /// Parses the stored tag.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "host_suffix" => Some(PatternType::HostSuffix),
            "host_contains" => Some(PatternType::HostContains),
            "url_contains" => Some(PatternType::UrlContains),
            "extension" => Some(PatternType::Extension),
            _ => None,
        }
    }

    /// Stable stored tag.
    pub fn as_str(&self) -> &'static str {
        match self {
            PatternType::HostSuffix => "host_suffix",
            PatternType::HostContains => "host_contains",
            PatternType::UrlContains => "url_contains",
            PatternType::Extension => "extension",
        }
    }
}

/// Normalises a host for comparison: lowercase, no trailing dot, IDNA
/// (punycode) form when it parses as a URL host.
fn normalize_host(host: &str) -> String {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.starts_with('[') {
        return host.trim_matches(['[', ']']).to_owned();
    }
    // IDNA-encode Unicode hosts so `münchen.de` matches the punycode host
    // extracted from a URL. Parsing through the url crate is the encoder.
    if !host.is_ascii() {
        if let Ok(parsed) = url::Url::parse(&format!("http://{host}/")) {
            if let Some(h) = parsed.host_str() {
                return h.trim_end_matches('.').to_ascii_lowercase();
            }
        }
    }
    host
}

/// Extracts the lowercase host from a URL (`scheme://[user@]host[:port]/…`).
/// Returns an empty string when no host is present. Unicode hosts are
/// returned in punycode; a trailing dot is stripped.
pub fn url_host(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            return normalize_host(host);
        }
        // Opaque-path URLs (magnet:) have no host.
        if parsed.cannot_be_a_base() {
            return String::new();
        }
    }
    let after_scheme = match url.split_once("://") {
        Some((_, rest)) => rest,
        None => return String::new(),
    };
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let host = if hostport.starts_with('[') {
        match hostport.find(']') {
            Some(end) => &hostport[1..end],
            None => hostport,
        }
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    normalize_host(host)
}

/// Extracts the lowercase URL scheme (`http`, `https`, `ftp`, `magnet`, …).
/// Returns empty unless the scheme is syntactically valid.
pub fn url_scheme(url: &str) -> String {
    match url.split_once(':') {
        Some((scheme, _))
            if !scheme.is_empty()
                && scheme
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            scheme.to_ascii_lowercase()
        }
        _ => String::new(),
    }
}

/// Whether the scheme is in the accept list (docs/02 section 8):
/// http, https, ftp, magnet only. Hierarchical schemes must have an
/// authority (`http:evil` is rejected); magnet must carry a query.
pub fn scheme_accepted(url: &str) -> bool {
    match url_scheme(url).as_str() {
        "http" | "https" | "ftp" => {
            let rest = url.split_once("://").map(|(_, r)| r).unwrap_or("");
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            let hostport = authority.rsplit('@').next().unwrap_or("");
            !hostport.is_empty()
        }
        "magnet" => url
            .split_once(':')
            .is_some_and(|(_, rest)| rest.starts_with('?')),
        _ => false,
    }
}

fn percent_decode_path(path: &str) -> String {
    let bytes = path.as_bytes();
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
    String::from_utf8_lossy(&out).into_owned()
}

/// Tests one rule pattern against a URL.
pub fn rule_matches(kind: PatternType, pattern: &str, url: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    if pat.is_empty() {
        return false;
    }
    match kind {
        PatternType::HostSuffix => {
            // A leading dot in the pattern is conventional (`.example.com`)
            // and must not make the rule unmatchable.
            let pat = normalize_host(pat.trim_start_matches('.'));
            if pat.is_empty() {
                return false;
            }
            let host = url_host(url);
            host == pat || host.ends_with(&format!(".{pat}"))
        }
        PatternType::HostContains => {
            let pat = normalize_host(pat.trim_start_matches('.'));
            !pat.is_empty() && url_host(url).contains(&pat)
        }
        PatternType::UrlContains => {
            // Match scheme+host+path only: never userinfo, query or
            // fragment, so a rule cannot fire on a credential/token.
            let target = match url::Url::parse(url) {
                Ok(parsed) => format!(
                    "{}://{}{}",
                    parsed.scheme(),
                    parsed.host_str().unwrap_or(""),
                    parsed.path()
                ),
                Err(_) => {
                    let no_query = url.split(['?', '#']).next().unwrap_or(url);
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
            };
            target.to_ascii_lowercase().contains(&pat)
        }
        PatternType::Extension => {
            let path = url.split(['?', '#']).next().unwrap_or(url);
            let ext = pat.trim_start_matches('.');
            if ext.is_empty() {
                return false;
            }
            percent_decode_path(path)
                .to_ascii_lowercase()
                .ends_with(&format!(".{ext}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_suffix_normalisation() {
        assert!(rule_matches(
            PatternType::HostSuffix,
            ".example.com",
            "https://www.example.com/f.zip"
        ));
        assert!(rule_matches(
            PatternType::HostSuffix,
            "example.com",
            "https://example.com./f.zip"
        ));
        assert!(rule_matches(
            PatternType::HostSuffix,
            "münchen.de",
            "https://xn--mnchen-3ya.de/f.zip"
        ));
        assert!(!rule_matches(
            PatternType::HostSuffix,
            "example.com",
            "https://badexample.com/f.zip"
        ));
    }

    #[test]
    fn scheme_requires_authority() {
        assert!(!scheme_accepted("http:evil"));
        assert!(!scheme_accepted("https:///path"));
        assert!(scheme_accepted("https://example.com/f"));
        assert!(scheme_accepted("ftp://example.com/f"));
        assert!(scheme_accepted("magnet:?xt=urn:btih:abc"));
        assert!(!scheme_accepted("magnet:xyz"));
        assert!(!scheme_accepted("file:///etc/passwd"));
    }

    #[test]
    fn url_contains_ignores_credentials_and_query() {
        assert!(!rule_matches(
            PatternType::UrlContains,
            "secret",
            "https://user:secret@example.com/f?token=secret"
        ));
        assert!(rule_matches(
            PatternType::UrlContains,
            "example.com/f",
            "https://user:secret@example.com/f?token=secret"
        ));
    }

    #[test]
    fn extension_percent_encoded() {
        assert!(rule_matches(
            PatternType::Extension,
            "zip",
            "https://example.com/f%2Ezip?x=1"
        ));
        assert!(rule_matches(
            PatternType::Extension,
            ".zip",
            "https://example.com/f.ZIP"
        ));
    }
}
