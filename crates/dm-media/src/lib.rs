//! yt-dlp media engine (docs/06).
//!
//! - [`probe`]: `yt-dlp -J` probing into typed models, 30 s timeout,
//!   10 min cache in [`delegate::MediaManager`].
//! - [`components`]: managed yt-dlp / Deno / ffmpeg downloads with
//!   checksum verification and rollback (never bundled, docs/06 §2).
//! - [`delegate`]: Delegate-mode execution — yt-dlp downloads/merges,
//!   JSON progress lines, pause/resume/cancel with process-tree
//!   cleanup, max 2 simultaneous jobs.
//! - [`error`]: docs/06 §8 guided-fix taxonomy + secret redaction.
//!
//! Accelerated mode (docs/06 §3) is not in this milestone; Delegate is
//! the default and fallback. The original spike surface
//! (`probe_args`, `parse_probe`, `parse_progress_line`) is preserved.

pub mod accelerated;
#[cfg(target_os = "android")]
pub mod android;
pub mod components;
pub mod delegate;
pub mod error;
pub mod ffmpeg;
pub mod link_kind;
pub mod model;
pub mod native_extract;
pub mod probe;
pub mod proc;
pub mod publish_plan;
pub mod site_allowlist;

pub use accelerated::{is_plain_https_format, AcceleratedJob, AcceleratedParams};
pub use components::{
    ComponentEntry, ComponentKind, ComponentManager, InstalledComponent, UpdateStatus,
    VersionRecord, UPDATE_CHECK_INTERVAL_SECS,
};
pub use delegate::{
    downgrade_selector_without_ffmpeg, youtube_player_clients, DelegateJob, JobSnapshot, JobSpec,
    MediaManager, Stage, DEFAULT_OUTPUT_TEMPLATE, DOWNLOAD_TEMPLATE, MAX_PARALLEL_JOBS,
    PROBE_CACHE_TTL,
};
pub use error::{classify, redact, ErrorKind, MediaError};
pub use ffmpeg::{bundled_ffmpeg_in, bundled_ffmpeg_pair_in};
pub use link_kind::{classify_link, is_file_host, LinkKind};
pub use model::{
    parse_progress_line, preset_audio_format, preset_labels, preset_selector, quality_options,
    site_name_for_url, Chapter, EntryInfo, Format, MediaInfo, PresetLabel, Progress, QualityOption,
    Subtitle,
};
pub use probe::{
    build_probe_args, is_play_safe_allowed_host, is_youtube_host, parse_probe, probe_args,
    run_probe, sanitize_media_ext, validate_cookies, validate_media_url, validate_play_safe_result,
    validate_proxy, CookiesMode, JsRuntime, ProbeOptions, ScopedCookies,
    PLAY_SAFE_EXTRACTOR_PATTERN,
};
pub use proc::scrubbed_command;

/// Convenience probe with default options (30 s timeout, no auth).
/// Kept from the original spike surface.
pub fn probe_url(ytdlp: &std::path::Path, url: &str) -> Result<MediaInfo, MediaError> {
    run_probe(ytdlp, url, &ProbeOptions::default())
}
