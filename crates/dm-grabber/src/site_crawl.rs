//! Isolated bounded crawl core. This does not publish files or expose a UI/API.
//! A caller must first fetch a robots policy using `robots_fetch`, and must
//! independently implement safe destination publication and offline relinking.
use crate::frontier::{Frontier, FrontierError, Limits};
use crate::html::{self, HtmlError};
use crate::net::{FetchError, FetchHop, Fetcher};
use crate::robots::RobotsError;
use crate::robots_fetch::OriginRobots;
use std::time::Duration;
use url::Url;

const MAX_PAGES: usize = 256;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PAGE: u64 = 256 * 1024;
const MAX_REQUESTS: usize = 512;
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum CrawlError {
    #[error("crawl limits are invalid")]
    Limits,
    #[error("crawl exceeded its request or redirect limit")]
    RequestLimit,
    #[error("redirect outside the starting origin")]
    Scope,
    #[error("site capture was cancelled")]
    Cancelled,
    #[error(transparent)]
    Frontier(#[from] FrontierError),
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error(transparent)]
    Robots(#[from] RobotsError),
    #[error(transparent)]
    Html(#[from] HtmlError),
}

/// Raw, bounded response retained in memory; not sanitized and not safe to
/// open as a local web page. Never interpret response content as trusted HTML.
pub struct CrawledPage {
    pub url: Url,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// Sequential crawl using a policy already fetched for the start origin. All
/// redirects are checked individually. A one-second delay precedes every page
/// request; robots retrieval happens separately and must use the same policy.
pub fn crawl(
    fetcher: &Fetcher,
    start: Url,
    limits: Limits,
    robots: &OriginRobots,
) -> Result<Vec<CrawledPage>, CrawlError> {
    crawl_cancellable(fetcher, start, limits, robots, || false)
}

/// Cooperative cancellation is checked between network operations and after
/// the polite delay. A blocking fetch may still take its network timeout.
pub fn crawl_cancellable(
    fetcher: &Fetcher,
    start: Url,
    limits: Limits,
    robots: &OriginRobots,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<CrawledPage>, CrawlError> {
    // Honour robots crawl-delay (C29), at least the 1 s politeness
    // floor, capped so a hostile policy cannot stall forever.
    let delay = Duration::from_secs(robots.crawl_delay().unwrap_or(1).clamp(1, 120));
    crawl_with_cancel(
        start,
        limits,
        robots,
        |url, max, scope| fetcher.fetch_one(url, max, scope),
        || std::thread::sleep(delay),
        cancelled,
    )
}

/// Validate limits + start URL without any network/filesystem side
/// effect (C28), so callers can reject before fetching robots or
/// reserving an output file.
pub fn validate_limits(start: &Url, limits: Limits) -> Result<(), CrawlError> {
    if limits.max_pages == 0
        || limits.max_pages > MAX_PAGES
        || limits.max_bytes == 0
        || limits.max_bytes > MAX_BYTES
    {
        return Err(CrawlError::Limits);
    }
    Frontier::new(start.clone(), limits)?;
    Ok(())
}

fn crawl_with_cancel(
    start: Url,
    limits: Limits,
    robots: &OriginRobots,
    mut fetch: impl FnMut(Url, usize, &dyn Fn(&Url) -> bool) -> Result<FetchHop, FetchError>,
    mut wait: impl FnMut(),
    cancelled: impl Fn() -> bool,
) -> Result<Vec<CrawledPage>, CrawlError> {
    if cancelled() {
        return Err(CrawlError::Cancelled);
    }
    validate_limits(&start, limits)?;
    let mut frontier = Frontier::new(start, limits)?;
    let mut pages = Vec::new();
    let mut requests = 0;
    while let Some((item, remaining)) = frontier.next_page()? {
        let mut url = item.url;
        let mut redirects = 0;
        loop {
            if cancelled() {
                return Err(CrawlError::Cancelled);
            }
            if !frontier.allows(&url) {
                return Err(CrawlError::Scope);
            }
            // A robots evaluation error skips this URL, not the
            // whole crawl (C27).
            match robots.allows(&url) {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    frontier.finish(0)?;
                    break;
                }
            }
            if requests >= MAX_REQUESTS {
                return Err(CrawlError::RequestLimit);
            }
            requests += 1;
            wait();
            if cancelled() {
                return Err(CrawlError::Cancelled);
            }
            let max = remaining.min(MAX_PAGE) as usize;
            let requested = url.clone();
            let result = fetch(url, max, &|candidate| frontier.allows(candidate))?;
            if cancelled() {
                return Err(CrawlError::Cancelled);
            }
            match result {
                FetchHop::Redirect(next) => {
                    if !frontier.allows(&next) {
                        return Err(CrawlError::Scope);
                    }
                    if redirects >= MAX_REDIRECTS {
                        return Err(CrawlError::RequestLimit);
                    }
                    redirects += 1;
                    url = next;
                }
                FetchHop::Page(page) => {
                    if page.url != requested || !frontier.allows(&page.url) {
                        return Err(CrawlError::Scope);
                    }
                    if page.body.len() > max {
                        return Err(CrawlError::Limits);
                    }
                    frontier.finish(page.body.len() as u64)?;
                    if page.status.is_success() {
                        let is_html = page
                            .content_type
                            .as_deref()
                            .and_then(|v| v.split(';').next())
                            .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/html"));
                        if is_html {
                            // One odd/non-UTF-8 page must not abort
                            // the crawl or discard fetched pages
                            // (C27): skip link discovery for it.
                            if let Ok(links) = html::discover_typed(
                                &page.body,
                                &page.url,
                                page.content_type.as_deref(),
                            ) {
                                for link in links {
                                    frontier.discover(&page.url, item.depth, link.as_str());
                                }
                            }
                        }
                        pages.push(CrawledPage {
                            url: page.url,
                            content_type: page.content_type,
                            body: page.body,
                        });
                    }
                    break;
                }
            }
        }
    }
    if cancelled() {
        return Err(CrawlError::Cancelled);
    }
    Ok(pages)
}
