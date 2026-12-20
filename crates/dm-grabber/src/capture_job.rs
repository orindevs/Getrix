//! Experimental end-to-end raw capture pipeline, not wired to the desktop app.
//! No output is written until all crawling succeeds. The result is a raw
//! archive, not an offline website; all safety and integration claims remain
//! unverified pending real tests.
use crate::capture::{self, CaptureError};
use crate::frontier::Limits;
use crate::net::{FetchError, Fetcher};
use crate::robots_fetch::{self, RobotsFetchError};
use crate::site_crawl::{self, CrawlError, CrawledPage};
use std::io::Write;
use std::path::Path;
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum CaptureJobError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error(transparent)]
    Robots(#[from] RobotsFetchError),
    #[error(transparent)]
    Crawl(#[from] CrawlError),
    #[error(transparent)]
    Output(#[from] CaptureError),
    #[error("invalid capture URL or output path")]
    Invalid,
}

/// Capture a same-origin site into a caller-owned writer. Network access starts
/// immediately; trackers/servers see the caller's IP. URLs, including queries,
/// are stored verbatim and may be sensitive. Callers must supply a new private
/// destination and handle partial output on errors. This function neither
/// publishes HTML nor confines a destination path.
pub fn capture_site(
    start: Url,
    limits: Limits,
    output: &mut impl Write,
) -> Result<usize, CaptureJobError> {
    capture_site_cancellable(start, limits, output, || false)
}

fn capture_site_cancellable(
    start: Url,
    limits: Limits,
    output: &mut impl Write,
    cancelled: impl Fn() -> bool,
) -> Result<usize, CaptureJobError> {
    if cancelled() {
        return Err(CrawlError::Cancelled.into());
    }
    // Validate before any network access (C28).
    site_crawl::validate_limits(&start, limits)?;
    let fetcher = Fetcher::new()?;
    let policy = robots_fetch::fetch_policy(&fetcher, &start, "Getrix")?;
    if cancelled() {
        return Err(CrawlError::Cancelled.into());
    }
    let pages = site_crawl::crawl_cancellable(&fetcher, start, limits, &policy, &cancelled)?;
    if cancelled() {
        return Err(CrawlError::Cancelled.into());
    }
    write_completed(pages, output)
}

/// Fixed conservative limits used by the experimental desktop entry point.
/// The caller must obtain explicit network consent before invoking this.
pub fn capture_desktop(
    start: &str,
    path: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<usize, CaptureJobError> {
    let limits = Limits {
        max_pages: 20,
        max_depth: 2,
        max_bytes: 1024 * 1024,
    };
    let url = Url::parse(start).map_err(|_| CaptureJobError::Invalid)?;
    // Parent directory must exist and be usable before we reserve
    // the output file or touch the network (C28).
    let parent_ok = path.parent().is_some_and(|parent| {
        std::fs::metadata(parent)
            .map(|m| m.is_dir())
            .unwrap_or(false)
    });
    if !path.is_absolute()
        || path.file_name().is_none()
        || !parent_ok
        || site_crawl::validate_limits(&url, limits).is_err()
    {
        return Err(CaptureJobError::Invalid);
    }
    capture_site_to_new_file_cancellable(url, limits, path, cancelled)
}

/// Reserve a new user-selected destination before contacting the network.
/// An existing destination is never replaced. An empty or partial file may be
/// left on any error; same-user directory moves are not confined. Windows
/// behavior is unverified. This is a research API, not a desktop command.
pub fn capture_site_to_new_file(
    start: Url,
    limits: Limits,
    path: &Path,
) -> Result<usize, CaptureJobError> {
    capture_site_to_new_file_cancellable(start, limits, path, || false)
}

fn capture_site_to_new_file_cancellable(
    start: Url,
    limits: Limits,
    path: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<usize, CaptureJobError> {
    if cancelled() {
        return Err(CrawlError::Cancelled.into());
    }
    // Validate before reserving the destination (C28), and remove
    // the reservation on failure so a retry with the same path is
    // not blocked by an empty leftover file.
    site_crawl::validate_limits(&start, limits)?;
    let mut output = capture::open_new_capture(path)?;
    let result =
        capture_site_cancellable(start, limits, &mut output, &cancelled).and_then(|count| {
            output
                .sync_all()
                .map(|()| count)
                .map_err(CaptureError::from)
                .map_err(CaptureJobError::from)
        });
    if result.is_err() {
        drop(output);
        let _ = std::fs::remove_file(path);
    }
    result
}

fn write_completed(
    pages: Vec<CrawledPage>,
    output: &mut impl Write,
) -> Result<usize, CaptureJobError> {
    let count = pages.len();
    capture::write_capture(&pages, output)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_limits_create_no_file() {
        let dir = std::env::temp_dir().join(format!("getrix-capture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.capture");
        let _ = std::fs::remove_file(&path);
        let start = Url::parse("https://example.com/").unwrap();
        let limits = Limits {
            max_pages: 10_000,
            max_depth: 99,
            max_bytes: 1024,
        };
        assert!(capture_site_to_new_file(start, limits, &path).is_err());
        assert!(!path.exists(), "no reservation may be left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
