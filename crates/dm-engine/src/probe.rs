//! URL probing (docs/10 §1): one HEAD (follow redirects, Range-capable
//! client), fallback GET, `Range: bytes=0-0` last resort. Returns the
//! final URL, total size, range support, validators and a filename hint.

use crate::error::EngineError;
use crate::util;
use reqwest::blocking::Client;
use std::time::Duration;

/// Result of probing a URL.
#[derive(Debug, Clone)]
pub struct ProbeResult {
    /// Final URL after redirects.
    pub final_url: String,
    /// Total size in bytes when the server reports it.
    pub total: Option<u64>,
    /// Whether the server honors `Range` requests (206 responses).
    pub accepts_ranges: bool,
    /// ETag validator (for If-Range resume).
    pub etag: Option<String>,
    /// Last-Modified validator (for If-Range resume).
    pub last_modified: Option<String>,
    /// Filename hint from Content-Disposition.
    pub filename_hint: Option<String>,
    /// Content-Type (parameters stripped), for add-sheet file preview.
    pub content_type: Option<String>,
}

fn header_str(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_owned())
}

/// Apply the configured proxy (if any) to a client builder.
/// Environment proxies are always disabled: the only proxy Getrix
/// uses is the one the user configured in Settings, so behaviour
/// never changes with `HTTP_PROXY` in the process environment.
/// An invalid proxy is an error, never a silent direct connection.
fn with_proxy(
    builder: reqwest::blocking::ClientBuilder,
    proxy: Option<&str>,
) -> Result<reqwest::blocking::ClientBuilder, EngineError> {
    let builder = builder.no_proxy();
    match proxy {
        None => Ok(builder),
        Some(raw) => {
            let validated = dm_core::proxy::parse_proxy_url(raw)
                .map_err(|e| EngineError::Invalid(format!("invalid proxy: {e}")))?;
            let proxy = reqwest::Proxy::all(&validated.url).map_err(|_| {
                EngineError::Invalid(format!(
                    "invalid proxy: {}",
                    validated.redacted()
                ))
            })?;
            Ok(builder.proxy(proxy))
        }
    }
}

/// Builds a probe client: follows up to 10 redirects, browser-ish
/// User-Agent, 10s connect / 30s response timeouts.
pub fn probe_client() -> Result<Client, EngineError> {
    probe_client_with_proxy(None)
}

/// Like [`probe_client`], routed through `proxy` when set.
pub fn probe_client_with_proxy(proxy: Option<&str>) -> Result<Client, EngineError> {
    with_proxy(
        Client::builder()
            .redirect(reqwest::redirect::Policy::limited(10))
            .user_agent("Getrix/0.1 (+https://getrix.example.invalid)")
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30)),
        proxy,
    )?
    .build()
    .map_err(|e| EngineError::Probe(e.to_string()))
}

/// Builds the download client: no total timeout (large files on
/// slow links legitimately run long). The stall timer (docs/10 §6)
/// is enforced by the reader-thread receive timeout in download.rs
/// (reqwest's blocking builder has no per-read timeout). The pool
/// keeps up to 32 idle connections for range fan-out.
pub fn download_client() -> Result<Client, EngineError> {
    download_client_with_read_timeout(Duration::from_secs(35))
}

/// Like [`download_client`], with TCP user timeout derived from the
/// stall timer so connections to dead peers are eventually reaped.
/// (reqwest's blocking builder exposes no per-read timeout, so a reader
/// thread abandoned on stall/cancel can still block on a silent but
/// ACKing server; see C14 residual.)
pub fn download_client_with_read_timeout(read_timeout: Duration) -> Result<Client, EngineError> {
    download_client_with_proxy(read_timeout, None)
}

/// Like [`download_client_with_read_timeout`], routed through
/// `proxy` when set (probe and range requests alike).
pub fn download_client_with_proxy(
    read_timeout: Duration,
    proxy: Option<&str>,
) -> Result<Client, EngineError> {
    let builder = Client::builder()
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent("Getrix/0.1 (+https://getrix.example.invalid)")
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(32)
        .tcp_nodelay(true);
    // reqwest exposes TCP_USER_TIMEOUT only on Android/Fuchsia/Linux
    // (not macOS or Windows); elsewhere the stall timer in
    // download.rs is the only dead-peer reaper.
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    let builder = builder.tcp_user_timeout(read_timeout);
    #[cfg(not(any(target_os = "android", target_os = "fuchsia", target_os = "linux")))]
    let _ = read_timeout;
    with_proxy(builder, proxy)?
        .build()
        .map_err(|e| EngineError::Probe(e.to_string()))
}

/// Probes `url` and reports size/range/validator support.
fn apply_headers(
    mut req: reqwest::blocking::RequestBuilder,
    headers: &[(String, String)],
) -> reqwest::blocking::RequestBuilder {
    for (name, value) in headers {
        // Engine-managed/framing headers from stored extras must not
        // corrupt the probe (C27): a stored Range makes HEAD report a
        // slice length as the total.
        if util::is_managed_header(name) {
            continue;
        }
        req = req.header(name.as_str(), value.as_str());
    }
    req
}

pub fn probe(url: &str, client: &Client) -> Result<ProbeResult, EngineError> {
    probe_with_headers(url, client, &[])
}

/// Like [`probe`], but sends extra request headers (Cookie, Referer,
/// User-Agent, ...) on both probe requests.
pub fn probe_with_headers(
    url: &str,
    client: &Client,
    headers: &[(String, String)],
) -> Result<ProbeResult, EngineError> {
    let safe_url = util::redact_url(url);
    // 1) HEAD. Any failure (405/501/403 bot walls, transport errors)
    // falls through to the GET probe instead of failing the download
    // outright (C09); the GET result decides.
    let mut head_result: Option<ProbeResult> = None;
    if let Ok(resp) = apply_headers(client.head(url), headers).send() {
        if resp.status().is_success() {
            let h = resp.headers().clone();
            let accepts = h
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));
            head_result = Some(ProbeResult {
                final_url: resp.url().to_string(),
                total: h
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse().ok()),
                accepts_ranges: accepts,
                etag: header_str(&h, "etag"),
                last_modified: header_str(&h, "last-modified"),
                content_type: header_str(&h, "content-type")
                    .map(|v| v.split(';').next().unwrap_or("").trim().to_owned())
                    .filter(|v| !v.is_empty()),
                filename_hint: h
                    .get("content-disposition")
                    .and_then(|v| v.to_str().ok())
                    .and_then(util::filename_from_disposition),
            });
        }
    }
    // A HEAD that proves ranges and a total needs no second request.
    if let Some(head) = &head_result {
        if head.accepts_ranges && head.total.is_some() {
            return Ok(head.clone());
        }
    }
    // 2) GET with Range 0-0: definitively confirms range support for the
    // many servers that omit Accept-Ranges on HEAD (C09), and is the
    // fallback when HEAD was refused.
    let get_result = (|| -> Result<ProbeResult, EngineError> {
        let resp = apply_headers(client.get(url), headers)
            .header("Range", "bytes=0-0")
            .send()
            // without_url: reqwest's Display appends the full URL,
            // which would re-leak the signed query safe_url redacted.
            .map_err(|e| {
                EngineError::Probe(format!("GET {safe_url} failed: {}", e.without_url()))
            })?;
        let status = resp.status();
        let h = resp.headers().clone();
        let hint = h
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .and_then(util::filename_from_disposition);
        if status == reqwest::StatusCode::PARTIAL_CONTENT {
            return Ok(ProbeResult {
                final_url: resp.url().to_string(),
                total: h
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(util::parse_content_range_total),
                accepts_ranges: true,
                etag: header_str(&h, "etag"),
                last_modified: header_str(&h, "last-modified"),
                filename_hint: hint,
                content_type: header_str(&h, "content-type")
                    .map(|v| v.split(';').next().unwrap_or("").trim().to_owned())
                    .filter(|v| !v.is_empty()),
            });
        }
        if status.is_success() {
            return Ok(ProbeResult {
                final_url: resp.url().to_string(),
                total: h
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse().ok()),
                accepts_ranges: false,
                etag: header_str(&h, "etag"),
                last_modified: header_str(&h, "last-modified"),
                filename_hint: hint,
                content_type: header_str(&h, "content-type")
                    .map(|v| v.split(';').next().unwrap_or("").trim().to_owned())
                    .filter(|v| !v.is_empty()),
            });
        }
        Err(EngineError::Probe(format!(
            "GET {safe_url} returned HTTP {status}"
        )))
    })();
    match (head_result, get_result) {
        (Some(head), Ok(get)) => Ok(ProbeResult {
            final_url: get.final_url,
            // A 206 Content-Range total is authoritative; a 200 GET
            // length must not override the HEAD total (a short GET body
            // would otherwise redefine the file size, S03/C02).
            total: if get.accepts_ranges {
                get.total.or(head.total)
            } else {
                head.total.or(get.total)
            },
            accepts_ranges: get.accepts_ranges,
            etag: get.etag.or(head.etag),
            last_modified: get.last_modified.or(head.last_modified),
            filename_hint: get.filename_hint.or(head.filename_hint),
            content_type: get.content_type.or(head.content_type),
        }),
        // GET confirmation failed but HEAD succeeded: trust HEAD.
        (Some(head), Err(_)) => Ok(head),
        (None, Ok(get)) => Ok(get),
        (None, Err(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_error_never_leaks_signed_query() {
        // Bind then drop to get a (very likely) closed loopback port.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let client = probe_client().unwrap();
        let url = format!("http://127.0.0.1:{port}/file.zip?token=SUPERSECRET&sig=abc");
        let err = probe(&url, &client).unwrap_err();
        let text = err.to_string();
        assert!(!text.contains("SUPERSECRET"), "{text}");
        assert!(!text.contains("sig=abc"), "{text}");
        assert!(!err.to_dm_error().message.contains("SUPERSECRET"));
    }

    #[test]
    fn invalid_proxy_fails_closed() {
        assert!(probe_client_with_proxy(Some("gopher://127.0.0.1:70")).is_err());
        assert!(probe_client_with_proxy(Some("socks5://127.0.0.1")).is_err());
        assert!(probe_client_with_proxy(Some("socks5://127.0.0.1:1080")).is_ok());
        assert!(download_client_with_proxy(
            Duration::from_secs(5),
            Some("http://user:pass@127.0.0.1:8080"),
        )
        .is_ok());
    }

    #[test]
    fn probe_actually_goes_through_http_proxy() {
        use std::io::{Read, Write};
        // One-shot HTTP proxy: records the request line (absolute URI
        // proves proxying) and answers the HEAD probe directly.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let _ = tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 1234\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let client =
            probe_client_with_proxy(Some(&format!("http://127.0.0.1:{proxy_port}"))).unwrap();
        // Unroutable origin: only the proxy can answer this.
        let probed = probe("http://downloads.example.invalid/file.zip", &client).unwrap();
        assert_eq!(probed.total, Some(1234));
        assert!(probed.accepts_ranges);
        let request = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            request.starts_with("HEAD http://downloads.example.invalid/file.zip"),
            "{request}"
        );
    }
}
