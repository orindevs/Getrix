//! Direct-only, redirect-by-redirect fetching with DNS pinning. Never invoke
//! the ordinary download engine for untrusted crawl links: it does not provide
//! this policy. This module is not a complete crawler or output sandbox.
use reqwest::{blocking::Client, header, redirect::Policy, StatusCode};
use std::{
    io::Read,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs},
    sync::mpsc::{self, SyncSender},
    time::Duration,
};
use url::{Host, Url};

const MAX_URL: usize = 8192;
const MAX_REDIRECTS: usize = 5;
const MAX_ADDRESSES: usize = 32;
const DNS_TIMEOUT: Duration = Duration::from_secs(5);
const NETWORK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("URL or address rejected by site grabber policy")]
    Rejected,
    #[error("DNS lookup failed or timed out")]
    Dns,
    #[error("network request failed")]
    Network,
    #[error("response exceeds configured byte limit")]
    TooLarge,
    #[error("invalid redirect")]
    Redirect,
}

/// Conservative public-unicast policy. Some globally routable special-use
/// addresses are deliberately denied; there is no private-network override in
/// the public fetcher. This cannot defend against a hostile local routing table.
pub fn public_ip(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(a) => public_v4(a),
        IpAddr::V6(a) => public_v6(a),
    }
}
fn public_v4(addr: Ipv4Addr) -> bool {
    let [a, b, c, _] = addr.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}
fn public_v6(addr: Ipv6Addr) -> bool {
    let s = addr.segments();
    // Only global unicast, except protocol-assignment, documentation, and
    // 6to4 ranges. IPv4-mapped, NAT64 and local IPv6 therefore fail closed.
    (s[0] & 0xe000) == 0x2000
        && !(s[0] == 0x2001 && s[1] < 0x0200)
        && !(s[0] == 0x2001 && s[1] == 0x0db8)
        && s[0] != 0x2002
        && !(s[0] == 0x3fff && (s[1] & 0xf000) == 0)
        // ISATAP can tunnel to an IPv4 destination under any IPv6 /64,
        // even one that otherwise looks global (RFC 5214 section 6.1).
        // Deny both identifier forms, including public IPv4 payloads.
        && !((s[4] == 0 || s[4] == 0x0200) && s[5] == 0x5efe)
}

fn validate_url(url: &Url) -> Result<(), FetchError> {
    // Trailing-dot hosts can miss the DNS pin if the HTTP client
    // normalizes them before lookup (S1): reject outright.
    if let Host::Domain(name) = url.host().unwrap_or(Host::Domain("")) {
        if name.ends_with('.') {
            return Err(FetchError::Rejected);
        }
    }
    if url.as_str().len() > MAX_URL
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host().is_none()
        || url.port_or_known_default().is_none_or(|p| p == 0)
    {
        return Err(FetchError::Rejected);
    }
    Ok(())
}

type Query = (String, u16, SyncSender<Result<Vec<SocketAddr>, ()>>);
type Lookup<'a> = dyn Fn(&str, u16) -> Result<Vec<SocketAddr>, FetchError> + 'a;
/// A single bounded worker prevents repeated DNS timeouts from spawning an
/// unbounded number of stuck resolver threads. OS DNS itself may outlive the
/// timeout; once its queue is full, new requests fail closed.
struct Dns {
    sender: SyncSender<Query>,
}
impl Dns {
    fn new() -> Result<Self, FetchError> {
        let (sender, rx) = mpsc::sync_channel::<Query>(1);
        std::thread::Builder::new()
            .name("getrix-grabber-dns".into())
            .spawn(move || {
                while let Ok((host, port, reply)) = rx.recv() {
                    let result = (host.as_str(), port)
                        .to_socket_addrs()
                        .map(|it| it.take(MAX_ADDRESSES + 1).collect())
                        .map_err(|_| ());
                    let _ = reply.send(result);
                }
            })
            .map_err(|_| FetchError::Dns)?;
        Ok(Self { sender })
    }
    fn lookup(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, FetchError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.sender
            .try_send((host.to_owned(), port, tx))
            .map_err(|_| FetchError::Dns)?;
        rx.recv_timeout(DNS_TIMEOUT)
            .map_err(|_| FetchError::Dns)?
            .map_err(|_| FetchError::Dns)
    }
}

pub struct Fetcher {
    dns: Dns,
}
/// One response, without following redirects. Redirect targets are untrusted
/// and must go through the same scope, DNS and address checks on the next hop.
pub enum FetchHop {
    Page(Page),
    Redirect(Url),
}

pub struct Page {
    pub url: Url,
    pub status: StatusCode,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}
impl Fetcher {
    pub fn new() -> Result<Self, FetchError> {
        Ok(Self { dns: Dns::new()? })
    }
    /// Fetches a URL and manually follows up to five redirects, applying the
    /// caller's scope predicate and public-address checks at *every* hop.
    /// The caller must apply its robots and politeness policy separately.
    pub fn fetch(
        &self,
        url: Url,
        max_bytes: usize,
        scope: &dyn Fn(&Url) -> bool,
    ) -> Result<Page, FetchError> {
        self.fetch_inner(
            url,
            max_bytes,
            scope,
            &|host, port| self.dns.lookup(host, port),
            public_ip,
        )
    }
    /// Performs exactly one request. The caller can apply robots, delay and
    /// request-count limits separately before *each* redirect. Does not read
    /// redirect bodies; body size is bounded for terminal responses only.
    /// This is not a complete network-traffic or crawl budget.
    pub fn fetch_one(
        &self,
        url: Url,
        max_bytes: usize,
        scope: &dyn Fn(&Url) -> bool,
    ) -> Result<FetchHop, FetchError> {
        self.fetch_one_inner(
            url,
            max_bytes,
            scope,
            &|host, port| self.dns.lookup(host, port),
            public_ip,
        )
    }

    fn fetch_inner(
        &self,
        mut url: Url,
        max_bytes: usize,
        scope: &dyn Fn(&Url) -> bool,
        lookup: &Lookup<'_>,
        allow: fn(IpAddr) -> bool,
    ) -> Result<Page, FetchError> {
        for hop in 0..=MAX_REDIRECTS {
            match self.fetch_one_inner(url, max_bytes, scope, lookup, allow)? {
                FetchHop::Page(page) => return Ok(page),
                FetchHop::Redirect(next) if hop < MAX_REDIRECTS => url = next,
                FetchHop::Redirect(_) => return Err(FetchError::Redirect),
            }
        }
        Err(FetchError::Redirect)
    }

    fn fetch_one_inner(
        &self,
        mut url: Url,
        max_bytes: usize,
        scope: &dyn Fn(&Url) -> bool,
        lookup: &Lookup<'_>,
        allow: fn(IpAddr) -> bool,
    ) -> Result<FetchHop, FetchError> {
        if max_bytes == 0 || max_bytes > 64 * 1024 * 1024 {
            return Err(FetchError::Rejected);
        }
        url.set_fragment(None);
        validate_url(&url)?;
        if !scope(&url) {
            return Err(FetchError::Rejected);
        }
        let port = url.port_or_known_default().ok_or(FetchError::Rejected)?;
        let host = url.host().ok_or(FetchError::Rejected)?;
        let addresses = match host {
            Host::Ipv4(a) => vec![SocketAddr::new(IpAddr::V4(a), port)],
            Host::Ipv6(a) => vec![SocketAddr::new(IpAddr::V6(a), port)],
            Host::Domain(name) => lookup(name, port)?,
        };
        if addresses.is_empty()
            || addresses.len() > MAX_ADDRESSES
            || addresses.iter().any(|a| a.port() != port || !allow(a.ip()))
        {
            return Err(FetchError::Rejected);
        }
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(NETWORK_TIMEOUT)
            .http1_only();
        if let Host::Domain(name) = host {
            builder = builder.resolve_to_addrs(name, &addresses);
        }
        let client = builder.build().map_err(|_| FetchError::Network)?;
        let mut response = client
            .get(url.clone())
            .send()
            .map_err(|_| FetchError::Network)?;
        let status = response.status();
        // Only true redirect statuses are followed (C31): 304/305
        // and other 3xx are terminal pages.
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .filter(|v| v.len() <= MAX_URL)
                .ok_or(FetchError::Redirect)?;
            let next = url.join(location).map_err(|_| FetchError::Redirect)?;
            // Drain a bounded slice of the redirect body so redirect
            // bandwidth is not entirely unaccounted (C31).
            let mut sink = Vec::new();
            let _ = response.by_ref().take(16 * 1024).read_to_end(&mut sink);
            return Ok(FetchHop::Redirect(next));
        }
        if response
            .content_length()
            .is_some_and(|n| n > max_bytes as u64)
        {
            return Err(FetchError::TooLarge);
        }
        // Cap content-type at fetch time (C30) so an over-long
        // header cannot fail the crawl later at archive write.
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|value| {
                let mut value = value.to_owned();
                if value.len() > 1024 {
                    let mut cut = 1024;
                    while !value.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    value.truncate(cut);
                }
                value
            });
        let mut body = Vec::new();
        response
            .by_ref()
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|_| FetchError::Network)?;
        if body.len() > max_bytes {
            return Err(FetchError::TooLarge);
        }
        Ok(FetchHop::Page(Page {
            url,
            status,
            content_type,
            body,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_dot_host_rejected() {
        let url = Url::parse("https://example.com./").unwrap();
        assert!(validate_url(&url).is_err());
        let url = Url::parse("https://example.com/").unwrap();
        assert!(validate_url(&url).is_ok());
    }

    #[test]
    fn public_ip_policy() {
        assert!(public_ip("8.8.8.8".parse().unwrap()));
        assert!(!public_ip("127.0.0.1".parse().unwrap()));
        assert!(!public_ip("192.168.1.1".parse().unwrap()));
        assert!(!public_ip("::1".parse().unwrap()));
    }
}
