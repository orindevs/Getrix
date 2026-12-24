//! URL probing (docs/10 §1): one HEAD (follow redirects, Range-capable
//! client), fallback GET, `Range: bytes=0-0` last resort. Returns the
//! final URL, total size, range support, validators and a filename hint.

use crate::error::EngineError;
use crate::util;
use reqwest::blocking::Client;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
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

/// True for a public unicast IP (not loopback/private/link-local/
/// reserved/multicast/documentation/CGNAT/benchmarking).
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(x == 0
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
                || (x == 203 && y == 0 && z == 113))
        }
        IpAddr::V6(a) => {
            let seg = a.segments();
            (seg[0] & 0xe000) == 0x2000
                && !(seg[0] == 0x2001 && seg[1] < 0x0200)
                && !(seg[0] == 0x2001 && seg[1] == 0x0db8)
                && seg[0] != 0x2002
                && !(seg[0] == 0x3fff && (seg[1] & 0xf000) == 0)
                && !((seg[4] == 0 || seg[4] == 0x0200) && seg[5] == 0x5efe)
        }
    }
}

/// True when a URL host is a non-public IP literal, localhost, a
/// single-label intranet name, or a private DNS suffix. Such an
/// origin is treated as an intentional LAN download (desktop-typed);
/// every other (public) origin gets SSRF guarding on redirects and
/// DNS resolution, so a public link cannot bounce into the LAN.
pub fn host_is_non_public(host: &str) -> bool {
    let host = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if let Ok(ip) = host.parse::<IpAddr>() {
        return !is_public_ip(ip);
    }
    !host.contains('.')
        || host == "localhost"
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
        .any(|suffix| host.ends_with(suffix))
}

/// SSRF guard applies to public origins only (see above).
pub fn url_needs_ssrf_guard(url: &str) -> bool {
    match reqwest::Url::parse(url) {
        Ok(parsed) => parsed
            .host_str()
            .is_some_and(|host| !host_is_non_public(host)),
        Err(_) => false,
    }
}

/// DNS resolver that fails closed when a name resolves to any
/// non-public address (DNS-rebinding / split-horizon SSRF). The
/// addresses returned are exactly the ones checked, so there is no
/// check-then-resolve TOCTOU window.
#[derive(Debug)]
struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            if host_is_non_public(&host) {
                return Err(format!("refusing non-public host {host}").into());
            }
            let addrs: Vec<SocketAddr> = (host.as_str(), 0)
                .to_socket_addrs()
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?
                .take(64)
                .collect();
            if addrs.is_empty() || addrs.iter().any(|a| !is_public_ip(a.ip())) {
                return Err(format!("host {host} resolves to a non-public address").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn guarded_builder(
    builder: reqwest::blocking::ClientBuilder,
    guard_private: bool,
) -> reqwest::blocking::ClientBuilder {
    // Redirects are followed manually (send_following_redirects) so
    // downgrade/private-target/header-replay rules can be enforced;
    // reqwest's built-in policy cannot strip custom headers.
    let builder = builder.redirect(reqwest::redirect::Policy::none());
    if guard_private {
        builder.dns_resolver(Arc::new(PublicOnlyResolver))
    } else {
        builder
    }
}

/// Headers safe to replay to a different host on redirect. Every
/// other caller header (Cookie, Authorization, Referer, API keys,
/// site-specific tokens) stays on the original host.
fn header_replayable_cross_host(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "user-agent" | "accept" | "accept-language" | "accept-encoding"
    )
}

/// Send one request following redirects manually (max 10):
/// - https -> http downgrade is refused;
/// - when `guard_private`, redirect targets with non-public
///   literal/intranet hosts are refused (DNS names are bound by
///   the client's PublicOnlyResolver);
/// - caller headers are only replayed to the original host:port
///   (benign UA/Accept headers excepted); `extra` engine headers
///   (Range/If-Range) always travel.
pub fn send_following_redirects(
    client: &Client,
    method: reqwest::Method,
    url: &str,
    headers: &[(String, String)],
    extra: &[(String, String)],
    guard_private: bool,
) -> Result<reqwest::blocking::Response, EngineError> {
    send_following_redirects_body(client, method, url, headers, extra, guard_private, None)
}

/// [`send_following_redirects`] with an optional request body.
/// The body (and its Content-Type) is dropped when a redirect
/// converts the request to GET (301/302/303 for non-GET/HEAD);
/// 307/308 replay it only to the same origin — a cross-origin
/// 307/308 is refused rather than leaking the payload.
pub fn send_following_redirects_body(
    client: &Client,
    method: reqwest::Method,
    url: &str,
    headers: &[(String, String)],
    extra: &[(String, String)],
    guard_private: bool,
    body: Option<(String, &'static str)>,
) -> Result<reqwest::blocking::Response, EngineError> {
    let mut current =
        reqwest::Url::parse(url).map_err(|_| EngineError::Probe("invalid URL".into()))?;
    if !matches!(current.scheme(), "http" | "https") || current.host_str().is_none() {
        return Err(EngineError::Probe(
            "only http/https URLs are supported".into(),
        ));
    }
    let origin_host = current.host_str().unwrap_or_default().to_ascii_lowercase();
    let origin_port = current.port_or_known_default();
    let mut method = method;
    let mut body = body;
    for hop in 0..=10 {
        let same_origin = current
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(&origin_host))
            && current.port_or_known_default() == origin_port;
        let mut req = client.request(method.clone(), current.clone());
        for (name, value) in headers {
            if util::is_managed_header(name) {
                continue;
            }
            if !same_origin && !header_replayable_cross_host(name) {
                continue;
            }
            req = req.header(name.as_str(), value.as_str());
        }
        for (name, value) in extra {
            req = req.header(name.as_str(), value.as_str());
        }
        if let Some((payload, content_type)) = &body {
            req = req
                .header(reqwest::header::CONTENT_TYPE, *content_type)
                .body(payload.clone());
        }
        let resp = req
            .send()
            .map_err(|e| EngineError::Probe(e.without_url().to_string()))?;
        let status = resp.status();
        if !status.is_redirection() {
            return Ok(resp);
        }
        let Some(location) = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
        else {
            return Ok(resp);
        };
        if hop == 10 {
            return Err(EngineError::Probe("too many redirects".into()));
        }
        let next = current
            .join(&location)
            .map_err(|_| EngineError::Probe("invalid redirect location".into()))?;
        if !matches!(next.scheme(), "http" | "https") || next.host_str().is_none() {
            return Err(EngineError::Probe(
                "refusing redirect to a non-http(s) URL".into(),
            ));
        }
        if guard_private && next.host_str().is_some_and(host_is_non_public) {
            return Err(EngineError::Probe(
                "refusing redirect to a local/private address".into(),
            ));
        }
        if current.scheme() == "https" && next.scheme() == "http" {
            return Err(EngineError::Probe(
                "refusing https to http redirect downgrade".into(),
            ));
        }
        let preserves = matches!(
            status,
            reqwest::StatusCode::TEMPORARY_REDIRECT | reqwest::StatusCode::PERMANENT_REDIRECT
        );
        if body.is_some() && preserves {
            let same = next
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case(&origin_host))
                && next.port_or_known_default() == origin_port;
            if !same {
                return Err(EngineError::Probe(
                    "refusing cross-origin redirect that would replay the request body".into(),
                ));
            }
        }
        if !preserves && method != reqwest::Method::GET && method != reqwest::Method::HEAD {
            method = reqwest::Method::GET;
            body = None;
        }
        current = next;
    }
    Err(EngineError::Probe("too many redirects".into()))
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
                EngineError::Invalid(format!("invalid proxy: {}", validated.redacted()))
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
    probe_client_with_proxy_guarded(proxy, false)
}

/// Like [`probe_client_with_proxy`]; `guard_private` binds DNS
/// resolution to public addresses only (public-origin SSRF guard).
pub fn probe_client_with_proxy_guarded(
    proxy: Option<&str>,
    guard_private: bool,
) -> Result<Client, EngineError> {
    with_proxy(
        guarded_builder(
            Client::builder()
                .user_agent("Getrix/0.1 (+https://getrix.example.invalid)")
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30)),
            guard_private,
        ),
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
    download_client_with_proxy_guarded(read_timeout, proxy, false)
}

/// Like [`download_client_with_proxy`]; `guard_private` binds DNS
/// resolution to public addresses only (public-origin SSRF guard).
pub fn download_client_with_proxy_guarded(
    read_timeout: Duration,
    proxy: Option<&str>,
    guard_private: bool,
) -> Result<Client, EngineError> {
    let builder = guarded_builder(
        Client::builder()
            .user_agent("Getrix/0.1 (+https://getrix.example.invalid)")
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(32)
            .tcp_nodelay(true),
        guard_private,
    );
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
#[allow(dead_code)]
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
    let guard = url_needs_ssrf_guard(url);
    // 1) HEAD. Any failure (405/501/403 bot walls, transport errors)
    // falls through to the GET probe instead of failing the download
    // outright (C09); the GET result decides.
    let mut head_result: Option<ProbeResult> = None;
    if let Ok(resp) =
        send_following_redirects(client, reqwest::Method::HEAD, url, headers, &[], guard)
    {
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
        let resp = send_following_redirects(
            client,
            reqwest::Method::GET,
            url,
            headers,
            &[("Range".to_string(), "bytes=0-0".to_string())],
            guard,
        )
        .map_err(|e| EngineError::Probe(format!("GET {safe_url} failed: {e}")))?;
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
    fn ssrf_guard_classification() {
        assert!(url_needs_ssrf_guard("https://example.com/file.zip"));
        assert!(url_needs_ssrf_guard("https://8.8.8.8/file.zip"));
        assert!(!url_needs_ssrf_guard("http://127.0.0.1:8080/file.zip"));
        assert!(!url_needs_ssrf_guard("http://192.168.1.10/file.zip"));
        assert!(!url_needs_ssrf_guard("http://nas/file.zip"));
        assert!(!url_needs_ssrf_guard("http://router.local/file.zip"));
        assert!(host_is_non_public("169.254.169.254"));
        assert!(host_is_non_public("[::1]"));
        assert!(!host_is_non_public("cdn.example.com"));
        assert!(is_public_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_public_ip("100.64.1.1".parse().unwrap()));
        assert!(!is_public_ip("::ffff:127.0.0.1".parse().unwrap()));
    }

    #[test]
    fn redirect_strips_custom_headers_cross_origin() {
        use std::io::{Read, Write};
        fn serve_once(response: String) -> (String, std::sync::mpsc::Receiver<String>) {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let _ = tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            (format!("http://{addr}"), rx)
        }
        // Target echoes nothing; we inspect the request it received.
        let (target, target_rx) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into(),
        );
        let (origin, _origin_rx) = serve_once(format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}/file\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        let client = probe_client().unwrap();
        let headers = vec![
            ("Cookie".to_string(), "sid=secret".to_string()),
            ("X-Api-Key".to_string(), "key123".to_string()),
            ("User-Agent".to_string(), "TestAgent/1".to_string()),
        ];
        let resp = send_following_redirects(
            &client,
            reqwest::Method::GET,
            &format!("{origin}/file"),
            &headers,
            &[],
            false,
        )
        .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let seen = target_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .to_ascii_lowercase();
        assert!(!seen.contains("sid=secret"), "{seen}");
        assert!(!seen.contains("key123"), "{seen}");
        assert!(seen.contains("testagent/1"), "{seen}");
    }

    #[test]
    fn guarded_redirect_to_private_refused() {
        // Public origin (guard on) redirecting to loopback: refused
        // before any connection to the target. The origin itself is
        // loopback here, so drive the helper with guard=true
        // explicitly to exercise the target check.
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/admin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let client = probe_client().unwrap();
        let err = send_following_redirects(
            &client,
            reqwest::Method::GET,
            &format!("http://{addr}/file"),
            &[],
            &[],
            true,
        )
        .unwrap_err();
        assert!(err.to_string().contains("private"), "{err}");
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
