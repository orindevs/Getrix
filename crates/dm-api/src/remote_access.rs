//! Non-integrated authorization policy for a future read-only remote UI.
//!
//! This module neither starts a listener nor provides TLS, HTTP parsing,
//! rate-limiting, secure credential delivery, host validation, or persistence.
//! Those controls must be implemented and verified separately before network
//! exposure. The existing loopback API must never be proxied as a substitute.
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use url::Url;

const TOKEN_BYTES: usize = 32;
const MAX_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, PartialEq, Eq)]
pub enum AccessError {
    InvalidOrigin,
    InvalidAuthority,
    InvalidLifetime,
    RandomUnavailable,
}
impl std::fmt::Display for AccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidOrigin => "invalid HTTPS origin",
            Self::InvalidAuthority => "invalid network authority",
            Self::InvalidLifetime => "invalid access lifetime",
            Self::RandomUnavailable => "secure random source unavailable",
        })
    }
}
impl std::error::Error for AccessError {}

fn canonical_origin(input: &str) -> Result<String, AccessError> {
    if input.len() > 2048 {
        return Err(AccessError::InvalidOrigin);
    }
    let parsed = Url::parse(input).map_err(|_| AccessError::InvalidOrigin)?;
    if parsed.scheme() != "https"
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.port() == Some(0)
    {
        return Err(AccessError::InvalidOrigin);
    }
    Ok(parsed.origin().ascii_serialization())
}

/// A short-lived single-origin read-only authorization grant. It is not a
/// session manager and must never be logged or placed in a URL.
#[derive(Clone)]
pub struct RemoteGrant {
    origin: String,
    token: [u8; TOKEN_BYTES],
    expires: Instant,
    revoked: bool,
}
impl RemoteGrant {
    pub fn issue(origin: &str, now: Instant, lifetime: Duration) -> Result<Self, AccessError> {
        Self::issue_with(origin, now, lifetime, |bytes| {
            getrandom::fill(bytes).map_err(|_| AccessError::RandomUnavailable)
        })
    }
    fn issue_with(
        origin: &str,
        now: Instant,
        lifetime: Duration,
        fill: impl FnOnce(&mut [u8]) -> Result<(), AccessError>,
    ) -> Result<Self, AccessError> {
        let origin = canonical_origin(origin)?;
        if lifetime.is_zero() || lifetime > MAX_LIFETIME {
            return Err(AccessError::InvalidLifetime);
        }
        let expires = now
            .checked_add(lifetime)
            .ok_or(AccessError::InvalidLifetime)?;
        let mut token = [0u8; TOKEN_BYTES];
        fill(&mut token)?;
        Ok(Self {
            origin,
            token,
            expires,
            revoked: false,
        })
    }
    /// Secret bearer value. Deliver over a separately secured trusted channel;
    /// never embed in links or query strings.
    pub fn token_hex(&self) -> String {
        self.token.iter().map(|b| format!("{b:02x}")).collect()
    }
    /// Whether this grant can no longer authorize anything.
    pub(crate) fn expired(&self, now: Instant) -> bool {
        self.revoked || now >= self.expires
    }
    pub fn revoke(&mut self) {
        self.revoked = true;
    }
    /// Host must name the exact HTTPS authority configured for this grant.
    /// This is not a substitute for TLS hostname validation by the client.
    pub fn permits_host(&self, authority: &str) -> bool {
        if authority.is_empty()
            || authority.len() > 2048
            || !authority.is_ascii()
            || authority
                .bytes()
                .any(|b| b <= b' ' || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@' | 0x7f))
        {
            return false;
        }
        canonical_origin(&format!("https://{authority}"))
            .ok()
            .as_deref()
            == Some(&self.origin)
    }
    /// Only an already TLS-authenticated transport may call this policy. The
    /// exact HTTP path is fixed to a read-only summary; no generic dispatcher.
    pub fn permits(
        &self,
        method: &str,
        path: &str,
        origin: &str,
        bearer: &str,
        now: Instant,
    ) -> bool {
        // Browsers send Origin on same-origin POST; a same-origin GET may
        // omit it. The transport must reject nonempty bodies; this policy
        // only authorizes the one read-only operation.
        if self.revoked
            || now >= self.expires
            || method != "POST"
            || path != "/api/summary"
            || canonical_origin(origin).ok().as_deref() != Some(&self.origin)
        {
            return false;
        }
        self.token_valid(bearer)
    }

    /// A plain-HTTP LAN grant bound to an exact `host:port` authority
    /// (user-approved phone-dashboard mode). Same token strength and
    /// lifetime rules as the HTTPS grant; `permits_lan` additionally
    /// enforces GET-only and the two fixed routes.
    pub fn issue_lan(
        authority: &str,
        now: Instant,
        lifetime: Duration,
    ) -> Result<Self, AccessError> {
        Self::issue_lan_with(authority, now, lifetime, |bytes| {
            getrandom::fill(bytes).map_err(|_| AccessError::RandomUnavailable)
        })
    }
    pub(crate) fn issue_lan_with(
        authority: &str,
        now: Instant,
        lifetime: Duration,
        fill: impl FnOnce(&mut [u8]) -> Result<(), AccessError>,
    ) -> Result<Self, AccessError> {
        let authority = canonical_lan_authority(authority)?;
        if lifetime.is_zero() || lifetime > MAX_LIFETIME {
            return Err(AccessError::InvalidLifetime);
        }
        let expires = now
            .checked_add(lifetime)
            .ok_or(AccessError::InvalidLifetime)?;
        let mut token = [0u8; TOKEN_BYTES];
        fill(&mut token)?;
        Ok(Self {
            origin: authority,
            token,
            expires,
            revoked: false,
        })
    }

    /// Authorizes the LAN dashboard's read-only GET routes. The Host header
    /// must match the bound authority exactly; same-origin GETs carry no
    /// Origin header, so identity rests on Host + bearer token.
    pub fn permits_lan(
        &self,
        method: &str,
        path: &str,
        host: &str,
        bearer: &str,
        now: Instant,
    ) -> bool {
        if self.revoked
            || now >= self.expires
            || method != "GET"
            || !matches!(path, "/" | "/api/summary")
        {
            return false;
        }
        if host.is_empty()
            || host.len() > 2048
            || !host.is_ascii()
            || !host.eq_ignore_ascii_case(&self.origin)
        {
            return false;
        }
        self.token_valid(bearer)
    }

    fn token_valid(&self, bearer: &str) -> bool {
        if bearer.len() != TOKEN_BYTES * 2 {
            return false;
        }
        let mut decoded = [0u8; TOKEN_BYTES];
        let raw = bearer.as_bytes();
        for (i, byte) in decoded.iter_mut().enumerate() {
            let nibble = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                _ => None,
            };
            let (Some(hi), Some(lo)) = (nibble(raw[i * 2]), nibble(raw[i * 2 + 1])) else {
                return false;
            };
            *byte = (hi << 4) | lo;
        }
        bool::from(self.token.ct_eq(&decoded))
    }
}

/// Validates a plain `host:port` authority for a LAN grant (no scheme,
/// path, query, fragment or userinfo; numeric nonzero port).
fn canonical_lan_authority(input: &str) -> Result<String, AccessError> {
    if input.is_empty() || input.len() > 2048 || !input.is_ascii() {
        return Err(AccessError::InvalidAuthority);
    }
    if input
        .bytes()
        .any(|b| b <= b' ' || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@' | 0x7f))
    {
        return Err(AccessError::InvalidAuthority);
    }
    let (host, port) = input
        .rsplit_once(':')
        .ok_or(AccessError::InvalidAuthority)?;
    if host.is_empty() || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AccessError::InvalidAuthority);
    }
    let port: u16 = port.parse().map_err(|_| AccessError::InvalidAuthority)?;
    if port == 0 {
        return Err(AccessError::InvalidAuthority);
    }
    Ok(format!("{}:{}", host.to_ascii_lowercase(), port))
}
