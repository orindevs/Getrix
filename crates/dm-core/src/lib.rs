//! Getrix core types shared by every crate (docs/02).
//!
//! Typed errors plus domain types: the download
//! state machine and rule matching shared by dm-store and dm-api.

/// Crate version re-exported for CLI/API version reporting.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod error;
pub mod new_output;
pub mod proxy;
pub mod rules;
pub mod schedule;
pub mod state;

pub use error::DmError;
pub use rules::{rule_matches, scheme_accepted, url_host, url_scheme, PatternType};
pub use state::{can_transition, DownloadState, PauseReason};

pub mod updater;
