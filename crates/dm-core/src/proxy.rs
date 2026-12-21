//! Shared proxy-URL validation (global `proxy_url` setting).
//!
//! One setting drives every network path: the direct-download engine
//! (reqwest), media probing/downloading (yt-dlp `--proxy`) and, for
//! SOCKS5, the torrent session. Validation lives here so all three
//! accept exactly the same URLs and a bad value fails at save time,
//! never silently falls back to a direct connection.

/// Schemes every consumer understands. `socks5h` resolves DNS at the
/// proxy; `socks5` resolves locally (reqwest/yt-dlp/librqbit all
/// accept both spellings). Torrent peer traffic can only use SOCKS5
/// (see [`ProxyUrl::is_socks`]).
pub const PROXY_SCHEMES: [&str; 4] = ["http", "https", "socks5", "socks5h"];

/// A validated, normalized proxy URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyUrl {
    /// Normalized `scheme://[user[:pass]@]host:port` (no path).
    pub url: String,
    /// Lowercase scheme, one of [`PROXY_SCHEMES`].
    pub scheme: String,
    /// Host (brackets stripped for IPv6 literals).
    pub host: String,
    /// Explicit port (required: every consumer needs one, and a
    /// default-port guess would differ per scheme).
    pub port: u16,
    /// True when credentials are embedded in the URL.
    pub has_credentials: bool,
}

impl ProxyUrl {
    /// Torrent peer/tracker traffic can only be proxied over SOCKS5;
    /// an HTTP(S) proxy must fail closed there, not go direct.
    pub fn is_socks(&self) -> bool {
        self.scheme == "socks5" || self.scheme == "socks5h"
    }

    /// `scheme://host:port` with any credentials removed — safe for
    /// logs, error messages and non-desktop API callers.
    pub fn redacted(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{}://{}:{}", self.scheme, host, self.port)
    }
}

/// Parse and validate a proxy URL. Empty/whitespace input is *not*
/// handled here — callers treat that as "proxy off".
pub fn parse_proxy_url(raw: &str) -> Result<ProxyUrl, String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 2048 {
        return Err("proxy URL is empty or too long".into());
    }
    if raw.chars().any(|c| c.is_control() || c == ' ') || raw.contains('#') {
        return Err("proxy URL contains whitespace, control characters or a fragment".into());
    }
    let parsed = url::Url::parse(raw).map_err(|_| "proxy URL is not a valid URL".to_string())?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !PROXY_SCHEMES.contains(&scheme.as_str()) {
        return Err(format!(
            "unsupported proxy scheme \"{scheme}\" (use http, https, socks5 or socks5h)"
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "proxy URL has no host".to_string())?
        .to_owned();
    let port = parsed
        .port()
        .filter(|p| *p != 0)
        .ok_or_else(|| "proxy URL must include a port, e.g. socks5://127.0.0.1:1080".to_string())?;
    if !matches!(parsed.path(), "" | "/") || parsed.query().is_some() {
        return Err("proxy URL must not contain a path or query".into());
    }
    // Rebuild from parts so the stored value is canonical (lowercase
    // scheme/host, no trailing slash) and credentials survive intact.
    let mut url = format!("{scheme}://");
    if !parsed.username().is_empty() {
        url.push_str(parsed.username());
        if let Some(password) = parsed.password() {
            url.push(':');
            url.push_str(password);
        }
        url.push('@');
    }
    if host.contains(':') {
        url.push_str(&format!("[{host}]"));
    } else {
        url.push_str(&host);
    }
    url.push_str(&format!(":{port}"));
    Ok(ProxyUrl {
        has_credentials: !parsed.username().is_empty(),
        url,
        scheme,
        host,
        port,
    })
}

/// Validate a stored setting value: `Ok(None)` = proxy off.
pub fn proxy_setting(raw: Option<&str>) -> Result<Option<ProxyUrl>, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => parse_proxy_url(value).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_supported_schemes_and_normalizes() {
        for (raw, scheme, socks) in [
            ("http://127.0.0.1:8080", "http", false),
            ("https://proxy.example:8443/", "https", false),
            ("socks5://127.0.0.1:1080", "socks5", true),
            ("SOCKS5H://user:pass@proxy.example:1080", "socks5h", true),
            ("socks5://[::1]:1080", "socks5", true),
        ] {
            let p = parse_proxy_url(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(p.scheme, scheme, "{raw}");
            assert_eq!(p.is_socks(), socks, "{raw}");
            assert!(!p.url.ends_with('/'), "{}", p.url);
        }
        let p = parse_proxy_url("SOCKS5H://user:pass@proxy.example:1080").unwrap();
        assert_eq!(p.url, "socks5h://user:pass@proxy.example:1080");
        assert!(p.has_credentials);
        assert_eq!(p.redacted(), "socks5h://proxy.example:1080");
    }

    #[test]
    fn rejects_unsafe_or_ambiguous_urls() {
        for raw in [
            "",
            "127.0.0.1:1080",          // no scheme
            "socks4://127.0.0.1:1080", // unsupported scheme
            "file:///etc/passwd",
            "socks5://127.0.0.1", // no port
            "socks5://127.0.0.1:0",
            "http://proxy.example:8080/path",
            "http://proxy.example:8080/?x=1",
            "http://proxy.example:8080/#frag",
            "http://proxy .example:8080",
            "--proxy=http://127.0.0.1:8080", // argv injection shape
        ] {
            assert!(parse_proxy_url(raw).is_err(), "accepted {raw:?}");
        }
    }

    #[test]
    fn empty_setting_means_off() {
        assert_eq!(proxy_setting(None).unwrap(), None);
        assert_eq!(proxy_setting(Some("  ")).unwrap(), None);
        assert!(proxy_setting(Some("socks5://127.0.0.1:1080"))
            .unwrap()
            .is_some());
        assert!(proxy_setting(Some("gopher://x:1")).is_err());
    }
}
