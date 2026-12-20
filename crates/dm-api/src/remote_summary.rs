//! A non-networked, read-only summary for a possible future remote UI.
//!
//! This module does not authenticate clients, serve HTTP, enable remote access,
//! or make aggregate activity non-sensitive. Never expose it on a network until
//! transport security, authentication, authorization, browser-origin controls,
//! rate limits, and independent verification have been implemented.
use dm_core::DownloadState;
use dm_store::DownloadRow;
use serde::Serialize;

const MAX_ROWS: usize = 1_000;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RemoteSummary {
    /// Number of rows used, not necessarily the number in the database.
    pub observed: u32,
    pub queued: u32,
    pub active: u32,
    pub paused: u32,
    pub completed: u32,
    pub failed: u32,
    pub cancelled: u32,
    pub downloaded_bytes: u64,
    /// Sum of known nonnegative sizes; does not include unknown sizes.
    pub known_size_bytes: u64,
    pub unknown_sizes: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SummaryError {
    TooManyRows,
}
impl std::fmt::Display for SummaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("too many downloads for remote summary")
    }
}
impl std::error::Error for SummaryError {}

/// Explicitly project only aggregate counts and sizes; no URL, filename,
/// path, headers, cookies, ID, tracker, or error text enters the result.
/// Callers must query a bounded list and label incomplete lists appropriately.
pub fn summarize(rows: &[DownloadRow]) -> Result<RemoteSummary, SummaryError> {
    if rows.len() > MAX_ROWS {
        return Err(SummaryError::TooManyRows);
    }
    Ok(summarize_values(
        rows.iter().map(|row| (row.state, row.downloaded, row.size)),
    ))
}

fn summarize_values(
    values: impl Iterator<Item = (DownloadState, i64, Option<i64>)>,
) -> RemoteSummary {
    let mut summary = RemoteSummary {
        observed: 0,
        queued: 0,
        active: 0,
        paused: 0,
        completed: 0,
        failed: 0,
        cancelled: 0,
        downloaded_bytes: 0,
        known_size_bytes: 0,
        unknown_sizes: 0,
    };
    for (state, downloaded, size) in values {
        summary.observed += 1;
        match state {
            DownloadState::Queued => summary.queued += 1,
            DownloadState::Probing
            | DownloadState::Downloading
            | DownloadState::Merging
            | DownloadState::Verifying => summary.active += 1,
            DownloadState::Paused => summary.paused += 1,
            DownloadState::Completed => summary.completed += 1,
            DownloadState::Failed => summary.failed += 1,
            DownloadState::Cancelled => summary.cancelled += 1,
        }
        summary.downloaded_bytes = summary
            .downloaded_bytes
            .saturating_add(downloaded.max(0) as u64);
        match size {
            Some(size) if size >= 0 => {
                summary.known_size_bytes = summary.known_size_bytes.saturating_add(size as u64)
            }
            _ => summary.unknown_sizes += 1,
        }
    }
    summary
}
