//! Getrix download engine: probe → dynamic split planner →
//! leased ranged workers with positional writes, retry/backoff, speed
//! limiting, `.part` + sidecar resume, and progress events.

pub mod bandwidth;
pub mod download;
pub mod error;
pub mod ftp;
pub mod ftp_job;
/// Experimental, non-integrated prefix-verifying FTP resume writer.
pub mod ftp_resume;
pub mod ftp_source;
pub mod ftp_transfer;
pub mod model;
pub mod plan;
pub mod probe;
pub mod publication;
pub mod util;

pub use download::{
    dedupe_candidate_name, destination_is_available, start, unique_destination_filename,
    DownloadHandle, DownloadOutcome, Running,
};
pub use error::EngineError;
pub use model::{DownloadOptions, Progress, Sidecar, State};

use serde::{Deserialize, Serialize};

/// Minimum segment size worth splitting (256 KiB, docs/10 §2).
pub const MIN_SPLIT: u64 = 256 * 1024;

/// A byte range `[start, end)` of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    /// Inclusive start offset.
    pub start: u64,
    /// Exclusive end offset.
    pub end: u64,
}

impl Segment {
    /// Creates a segment.
    pub fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    /// Length in bytes.
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    /// True when the segment has zero length.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes received so far (segments complete atomically, so
    /// this is either 0 or `len()`; kept for the store model).
    pub fn received(&self) -> u64 {
        self.len()
    }
}

/// Returns true when `segments` exactly cover `[0, total)` with no gaps
/// and no overlaps. Used by planner property tests.
pub fn covers_exactly(segments: &[Segment], total: u64) -> bool {
    if total == 0 {
        return segments.is_empty();
    }
    let mut sorted: Vec<Segment> = segments.to_vec();
    sorted.sort_by_key(|s| s.start);
    let mut cursor = 0u64;
    for s in &sorted {
        if s.start != cursor || s.end <= s.start {
            return false;
        }
        cursor = s.end;
    }
    cursor == total
}
