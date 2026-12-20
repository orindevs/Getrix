//! Typed error carried across crate and API boundaries (docs/02 section 7).
//!
//! Every error has a stable `code`, a human `message`, whether it is
//! `retryable`, and an optional actionable `hint`.

use serde::{Deserialize, Serialize};

/// Error type used by Getrix libraries (`thiserror`, per AGENTS.md).
#[derive(Debug, thiserror::Error, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[error("{code}: {message}")]
pub struct DmError {
    /// Stable machine-readable error code, e.g. `app_unreachable`.
    pub code: String,
    /// Human-readable explanation, safe to show in the UI.
    pub message: String,
    /// Whether retrying the operation may succeed.
    pub retryable: bool,
    /// Optional guided fix shown to the user (docs/06 error taxonomy style).
    pub hint: Option<String>,
}

impl DmError {
    /// Creates a non-retryable error with no hint.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
            hint: None,
        }
    }

    /// Creates a retryable error with a guided-fix hint.
    pub fn retryable(
        code: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: true,
            hint: Some(hint.into()),
        }
    }
}
