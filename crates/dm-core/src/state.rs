//! Download state machine (docs/02 section 5).
//!
//! `Queued, Probing, Downloading, Paused, Merging/Muxing, Verifying,
//! Completed`; any state may go to `Failed` or `Cancelled`. Transitions
//! persist (dm-store validates every transition through this table).

use serde::{Deserialize, Serialize};

/// Lifecycle state of a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadState {
    /// Waiting in a queue for a parallel slot.
    Queued,
    /// Probing the URL (size, ranges, validators).
    Probing,
    /// Actively transferring bytes.
    Downloading,
    /// Paused by the user; resumable from persisted state.
    Paused,
    /// Post-processing media (merge/mux); unused for direct downloads.
    Merging,
    /// Verifying integrity (checksum) before completion.
    Verifying,
    /// Finished successfully (terminal).
    Completed,
    /// Failed with a typed error; retry returns to `Queued`.
    Failed,
    /// Cancelled by the user; resumable like `Paused`.
    Cancelled,
}

impl DownloadState {
    /// Stable lowercase tag stored in SQLite and sent over the API.
    pub fn as_str(&self) -> &'static str {
        match self {
            DownloadState::Queued => "queued",
            DownloadState::Probing => "probing",
            DownloadState::Downloading => "downloading",
            DownloadState::Paused => "paused",
            DownloadState::Merging => "merging",
            DownloadState::Verifying => "verifying",
            DownloadState::Completed => "completed",
            DownloadState::Failed => "failed",
            DownloadState::Cancelled => "cancelled",
        }
    }

    /// Parses a stored tag. Unknown tags map to `Failed` so a corrupt or
    /// future value surfaces loudly instead of vanishing.
    pub fn parse(s: &str) -> Self {
        match s {
            "queued" => DownloadState::Queued,
            "probing" => DownloadState::Probing,
            "downloading" => DownloadState::Downloading,
            "paused" => DownloadState::Paused,
            "merging" => DownloadState::Merging,
            "verifying" => DownloadState::Verifying,
            "completed" => DownloadState::Completed,
            "cancelled" => DownloadState::Cancelled,
            _ => DownloadState::Failed,
        }
    }

    /// Terminal states never leave (except `Failed`/`Cancelled` retry).
    pub fn is_terminal(&self) -> bool {
        matches!(self, DownloadState::Completed)
    }
}

/// Persisted reason for a paused download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PauseReason {
    /// Not paused.
    None,
    /// Explicitly paused by the user, never resumed by the scheduler.
    User,
    /// Paused at a scheduler window boundary.
    Scheduler,
}

impl PauseReason {
    /// Stable database representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::User => "user",
            Self::Scheduler => "scheduler",
        }
    }
}

/// Legal transitions (docs/02 section 5). Same-state is always allowed
/// (idempotent updates). `Failed` may retry to `Queued`; `Cancelled` and
/// `Paused` may resume to `Queued`.
pub fn can_transition(from: DownloadState, to: DownloadState) -> bool {
    use DownloadState::*;
    if from == to {
        return true;
    }
    match from {
        Queued => matches!(to, Probing | Downloading | Paused | Failed | Cancelled),
        Probing => matches!(to, Downloading | Queued | Paused | Failed | Cancelled),
        Downloading => matches!(
            to,
            Paused | Merging | Verifying | Completed | Failed | Cancelled
        ),
        Paused => matches!(to, Queued | Probing | Downloading | Failed | Cancelled),
        Merging => matches!(to, Verifying | Paused | Completed | Failed | Cancelled),
        Verifying => matches!(to, Paused | Completed | Failed | Cancelled),
        Completed => false,
        Failed => matches!(to, Queued | Cancelled),
        Cancelled => matches!(to, Queued | Failed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pause_from_merging_and_verifying() {
        assert!(can_transition(
            DownloadState::Merging,
            DownloadState::Paused
        ));
        assert!(can_transition(
            DownloadState::Verifying,
            DownloadState::Paused
        ));
        assert!(!can_transition(
            DownloadState::Completed,
            DownloadState::Paused
        ));
    }
}
