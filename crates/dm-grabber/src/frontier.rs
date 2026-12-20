//! Bounded in-memory crawl frontier. This is not an integrated crawler.
//! Deliberately restricts all URLs to the starting origin, rather than
//! approximating registrable domains without a public suffix list.
use std::collections::{HashSet, VecDeque};
use url::Url;

const MAX_URL_BYTES: usize = 8192;
const HARD_URL_COUNT: usize = 10_000;
const HARD_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
const HARD_DEPTH: u16 = 32;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_pages: usize,
    pub max_depth: u16,
    pub max_bytes: u64,
}
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrontierError {
    #[error("invalid limits or start URL")]
    Invalid,
    #[error("a page is already in flight")]
    Busy,
    #[error("no page is in flight or response exceeds remaining budget")]
    Budget,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub url: Url,
    pub depth: u16,
}
pub struct Frontier {
    origin: url::Origin,
    limits: Limits,
    queue: VecDeque<Pending>,
    seen: HashSet<Url>,
    in_flight: bool,
    bytes: u64,
}
impl Frontier {
    pub fn new(mut start: Url, limits: Limits) -> Result<Self, FrontierError> {
        if limits.max_pages == 0
            || limits.max_pages > HARD_URL_COUNT
            || limits.max_bytes == 0
            || limits.max_bytes > HARD_TOTAL_BYTES
            || limits.max_depth > HARD_DEPTH
            || !valid(&start)
        {
            return Err(FrontierError::Invalid);
        }
        start.set_fragment(None);
        let origin = start.origin();
        let mut seen = HashSet::new();
        seen.insert(start.clone());
        Ok(Self {
            origin,
            limits,
            queue: VecDeque::from([Pending {
                url: start,
                depth: 0,
            }]),
            seen,
            in_flight: false,
            bytes: 0,
        })
    }
    pub fn allows(&self, url: &Url) -> bool {
        valid(url) && url.origin() == self.origin
    }
    /// Returns a single pending URL and its remaining aggregate body budget.
    /// The caller must finish or discard it before taking another.
    pub fn next_page(&mut self) -> Result<Option<(Pending, u64)>, FrontierError> {
        if self.in_flight {
            return Err(FrontierError::Busy);
        }
        if self.bytes >= self.limits.max_bytes {
            self.queue.clear();
            return Ok(None);
        }
        let next = self.queue.pop_front();
        if next.is_some() {
            self.in_flight = true;
        }
        Ok(next.map(|item| (item, self.limits.max_bytes - self.bytes)))
    }
    /// Account actual response bytes even for failed fetches. The caller must
    /// not fetch beyond the budget provided by `next_page`.
    pub fn finish(&mut self, bytes: u64) -> Result<(), FrontierError> {
        if !self.in_flight {
            return Err(FrontierError::Budget);
        }
        // Always clear in-flight (C31): a budget error must not wedge
        // the frontier into returning Busy forever. Over-budget
        // bytes are clamped to the limit so no further pages issue.
        self.in_flight = false;
        if bytes > self.limits.max_bytes - self.bytes {
            self.bytes = self.limits.max_bytes;
            return Err(FrontierError::Budget);
        }
        self.bytes += bytes;
        Ok(())
    }
    /// Add a single resolved link. A fixed-cap seen set bounds memory; URLs
    /// beyond the page budget are ignored, including malformed or off-origin
    /// links. `parent_depth` must come from a previously returned item.
    pub fn discover(&mut self, base: &Url, parent_depth: u16, reference: &str) -> bool {
        if parent_depth >= self.limits.max_depth
            || !self.allows(base)
            || reference.len() > MAX_URL_BYTES
            || self.seen.len() >= self.limits.max_pages
        {
            return false;
        }
        let Ok(mut url) = base.join(reference) else {
            return false;
        };
        url.set_fragment(None);
        if !self.allows(&url) || !self.seen.insert(url.clone()) {
            return false;
        }
        self.queue.push_back(Pending {
            url,
            depth: parent_depth + 1,
        });
        true
    }
}
fn valid(url: &Url) -> bool {
    url.as_str().len() <= MAX_URL_BYTES
        && matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default().is_some_and(|p| p != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_over_budget_does_not_wedge() {
        let start = Url::parse("https://example.com/").unwrap();
        let mut frontier = Frontier::new(
            start,
            Limits {
                max_pages: 4,
                max_depth: 2,
                max_bytes: 100,
            },
        )
        .unwrap();
        assert!(frontier.next_page().unwrap().is_some());
        assert!(frontier.finish(10_000).is_err());
        // Not Busy: budget exhausted, so no further pages.
        assert!(frontier.next_page().unwrap().is_none());
    }
}
