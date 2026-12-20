//! Conservative robots retrieval for a future crawler. This remains isolated:
//! there is no output publication, crawl UI or public site-grabber endpoint.
use crate::net::{FetchError, FetchHop, Fetcher};
use crate::robots::{RobotsError, RobotsPolicy};
use url::Url;

const MAX_ROBOTS_BYTES: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum RobotsFetchError {
    #[error("invalid crawl origin")]
    InvalidOrigin,
    #[error("robots redirect is outside the original origin or exceeds the limit")]
    Redirect,
    #[error("robots file could not be retrieved successfully")]
    Unavailable,
    #[error(transparent)]
    Network(#[from] FetchError),
    #[error(transparent)]
    Policy(#[from] RobotsError),
}

/// Robots policy bound to the exact origin from which it was obtained.
pub struct OriginRobots {
    origin: url::Origin,
    policy: RobotsPolicy,
}
impl OriginRobots {
    pub fn crawl_delay(&self) -> Option<u64> {
        self.policy.crawl_delay()
    }
    pub fn allows(&self, url: &Url) -> Result<bool, RobotsError> {
        if url.origin() != self.origin || !url.username().is_empty() || url.password().is_some() {
            return Err(RobotsError::Invalid);
        }
        self.policy.allows(url)
    }
}

/// Fetch a policy on the crawl's exact origin using the existing DNS-pinned
/// fetcher. Only HTTP 200 succeeds; all other statuses and fetch errors leave
/// callers without permission to crawl. Check this policy for every request,
/// including each page redirect. HTTP robots redirects are same-origin only.
pub fn fetch_policy(
    fetcher: &Fetcher,
    start: &Url,
    product: &str,
) -> Result<OriginRobots, RobotsFetchError> {
    fetch_policy_with(start, product, |url, max_bytes, scope| {
        fetcher.fetch_one(url, max_bytes, scope)
    })
}

fn fetch_policy_with(
    start: &Url,
    product: &str,
    mut fetch: impl FnMut(Url, usize, &dyn Fn(&Url) -> bool) -> Result<FetchHop, FetchError>,
) -> Result<OriginRobots, RobotsFetchError> {
    if !matches!(start.scheme(), "http" | "https")
        || start.host().is_none()
        || !start.username().is_empty()
        || start.password().is_some()
    {
        return Err(RobotsFetchError::InvalidOrigin);
    }
    let origin = start.origin();
    let scope =
        |url: &Url| url.origin() == origin && url.username().is_empty() && url.password().is_none();
    let mut url = start
        .join("/robots.txt")
        .map_err(|_| RobotsFetchError::InvalidOrigin)?;
    for hop in 0..=MAX_REDIRECTS {
        if !scope(&url) {
            return Err(RobotsFetchError::Redirect);
        }
        match fetch(url, MAX_ROBOTS_BYTES, &scope)? {
            FetchHop::Redirect(next) if hop < MAX_REDIRECTS && scope(&next) => url = next,
            FetchHop::Redirect(_) => return Err(RobotsFetchError::Redirect),
            FetchHop::Page(page) => {
                if !scope(&page.url) || page.status.as_u16() != 200 {
                    return Err(RobotsFetchError::Unavailable);
                }
                return Ok(OriginRobots {
                    origin,
                    policy: RobotsPolicy::parse(&page.body, product)?,
                });
            }
        }
    }
    Err(RobotsFetchError::Redirect)
}
