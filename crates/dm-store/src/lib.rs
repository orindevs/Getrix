//! SQLite persistence (docs/02 section 6): downloads, segments, queues,
//! categories, rules, sites, proxies, settings, media jobs, components
//! and FTS5 history. Versioned embedded migrations (`user_version`
//! pragma); shipped migrations are never edited (docs/03).
//!
//! The engine's `.part.json` sidecar remains the crash journal for byte
//! ranges (docs/10 section 4); this store mirrors segments at ~1 s
//! cadence via the queue manager in dm-api (docs/02 section 5).

use dm_core::{rule_matches, DmError};

/// Re-exported so downstream crates can name the state types.
pub use dm_core::{can_transition, DownloadState, PatternType, PauseReason};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Current schema version (applied by embedded migrations on open).
pub const SCHEMA_VERSION: u32 = 12;

/// Errors returned by the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite failure. Display is plain-language for the failures a
    /// user can act on (corrupt file, disk full, locked, cannot open);
    /// the raw SQLite text is kept only for unclassified errors.
    #[error("{}", sqlite_message(.0))]
    Sqlite(#[from] rusqlite::Error),
    /// Referenced row does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// State machine rejected the transition (docs/02 section 5).
    #[error("illegal state transition {from} -> {to}")]
    InvalidTransition {
        /// Current state tag.
        from: String,
        /// Requested state tag.
        to: String,
    },
    /// Invalid argument or integrity problem.
    #[error("invalid: {0}")]
    Invalid(String),
    /// The database file could not be created/accessed.
    #[error("Getrix could not open its database; check that the data folder exists and is writable ({0})")]
    Io(#[from] std::io::Error),
}

/// Result alias.
pub type Result<T> = std::result::Result<T, StoreError>;

/// Plain-language message for classified SQLite failures.
fn sqlite_message(e: &rusqlite::Error) -> String {
    use rusqlite::ErrorCode::*;
    match e.sqlite_error_code() {
        Some(DatabaseCorrupt | NotADatabase) => {
            "the Getrix database is damaged or is not a Getrix database;              restore a backup, or move the database file aside to start              fresh (downloaded files are not deleted)"
                .into()
        }
        Some(DiskFull) => {
            "not enough disk space for the Getrix database; free some space and retry".into()
        }
        Some(CannotOpen | ReadOnly | PermissionDenied) => {
            "Getrix could not open its database; check that the data folder              exists and is writable, and that no other copy of Getrix is using it"
                .into()
        }
        Some(DatabaseBusy | DatabaseLocked) => {
            "the Getrix database is busy; another copy of Getrix may be running".into()
        }
        _ => format!("database error: {e}"),
    }
}

impl StoreError {
    /// Maps to the shared typed error for API surfaces.
    pub fn to_dm_error(&self) -> DmError {
        match self {
            StoreError::Sqlite(e) => {
                use rusqlite::ErrorCode::*;
                match e.sqlite_error_code() {
                    Some(DatabaseCorrupt | NotADatabase) => DmError {
                        code: "database_corrupt".into(),
                        message: sqlite_message(e),
                        retryable: false,
                        hint: Some("restore a backup or move the database file aside".into()),
                    },
                    Some(DiskFull) => DmError::retryable(
                        "no_space",
                        sqlite_message(e),
                        "free disk space and retry",
                    ),
                    Some(DatabaseBusy | DatabaseLocked) => DmError::retryable(
                        "database_busy",
                        sqlite_message(e),
                        "close other copies of Getrix and retry",
                    ),
                    Some(CannotOpen | ReadOnly | PermissionDenied) => DmError {
                        code: "database_unavailable".into(),
                        message: sqlite_message(e),
                        retryable: false,
                        hint: Some("check the data folder permissions".into()),
                    },
                    _ => DmError::retryable(
                        "store_error",
                        format!("database error: {e}"),
                        "if this persists, check the data directory permissions",
                    ),
                }
            }
            StoreError::NotFound(what) => DmError::new("not_found", format!("not found: {what}")),
            StoreError::InvalidTransition { from, to } => DmError::new(
                "invalid_transition",
                format!("cannot move a download from {from} to {to}"),
            ),
            StoreError::Invalid(m) => DmError::new("invalid", m.clone()),
            StoreError::Io(_) => DmError {
                code: "database_unavailable".into(),
                message: self.to_string(),
                retryable: false,
                hint: Some("check the data folder permissions".into()),
            },
        }
    }
}

/// Current time in unix milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Generates a unique text id (`<prefix>_<128-bit random hex>`).
/// Random, not timestamp/pid/counter, so ids do not leak creation time
/// or invite guessing (C50).
pub fn new_id(prefix: &str) -> String {
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut bytes)
        })
        .is_ok();
    if !filled {
        // Fallback (non-Unix): xorshift over time/pid/counter. Still
        // unique in-process; unpredictability is best-effort there.
        static COUNTER: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
        let mut x = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ (std::process::id() as u64).rotate_left(32)
            ^ COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::SeqCst);
        for chunk in bytes.chunks_mut(8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            chunk.copy_from_slice(&x.to_le_bytes()[..chunk.len()]);
        }
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}_{hex}")
}

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::Invalid(message.into())
}

fn ensure_changed(changed: usize, id: &str) -> Result<()> {
    if changed == 0 {
        Err(StoreError::NotFound(id.to_owned()))
    } else {
        Ok(())
    }
}

fn validate_connections(value: Option<i64>) -> Result<()> {
    match value {
        Some(v) if !(1..=32).contains(&v) => Err(invalid("connections must be 1..=32")),
        _ => Ok(()),
    }
}

fn validate_speed(value: Option<i64>) -> Result<()> {
    match value {
        Some(v) if v < 0 => Err(invalid("speed limit must be >= 0")),
        _ => Ok(()),
    }
}

fn validate_name(name: &str, what: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(invalid(format!("{what} name must not be empty")));
    }
    Ok(trimmed.to_owned())
}

/// Normalises a site host the same way lookups derive it from a URL:
/// lowercase, no scheme/port/path/trailing dot, IDNA form (C45).
fn normalize_site_host(host: &str) -> String {
    let host = host.trim();
    if host.contains("://") {
        return dm_core::url_host(host);
    }
    dm_core::url_host(&format!("http://{host}/"))
}

fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// One row of the `downloads` table (docs/02 section 6).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DownloadRow {
    /// Primary key.
    pub id: String,
    /// Original URL.
    pub url: String,
    /// Final URL after redirects (set at probe/start).
    pub final_url: Option<String>,
    /// Referer to send, if any.
    pub referer: Option<String>,
    /// Extra headers as a JSON object string, if any.
    pub headers_json: Option<String>,
    /// Reference to cookies held in the OS keychain (never raw cookies).
    pub cookies_ref: Option<String>,
    /// Destination directory.
    pub save_path: String,
    /// File name (set at probe/start when not given by the user).
    pub filename: Option<String>,
    /// Total size in bytes when known.
    pub size: Option<i64>,
    /// Bytes downloaded so far.
    pub downloaded: i64,
    /// Lifecycle state.
    pub state: DownloadState,
    /// Last failure, when `state == failed`.
    pub error: Option<DmError>,
    /// Owning category.
    pub category_id: Option<String>,
    /// Owning queue.
    pub queue_id: String,
    /// Higher runs earlier within a queue.
    pub priority: i64,
    /// Manual order within (queue, priority).
    pub position: i64,
    /// Expected checksum (algorithm prefix, e.g. `sha256:…`).
    pub checksum_expected: Option<String>,
    /// Actual checksum computed on completion.
    pub checksum_actual: Option<String>,
    /// Source kind: direct | ytdlp | torrent | grabber.
    pub source: String,
    /// Private-mode download: kept out of history and non-desktop
    /// listings; the file itself is kept on completion.
    pub private: bool,
    /// ETag validator from probe.
    pub etag: Option<String>,
    /// Last-Modified validator from probe.
    pub last_modified: Option<String>,
    /// Parallel connections for this download.
    pub connections: i64,
    /// Per-download speed limit in bytes/sec (0 = none).
    pub speed_limit_bps: i64,
    /// Whether the queue manager may auto-start this download.
    pub auto_start: bool,
    /// Why this item was paused.
    pub pause_reason: PauseReason,
    /// Started explicitly rather than by the scheduler.
    pub manual_start: bool,
    /// Monotonically increasing revision for conditional state transitions.
    pub generation: i64,
    /// Stop intent persisted before engine signaling.
    pub pending_stop: PendingStop,
    /// Opaque, durable identifier of the most recent engine run, if any.
    pub run_id: Option<String>,
    /// Creation time (unix ms).
    pub created_at: i64,
    /// Last update time (unix ms).
    pub updated_at: i64,
}

/// Parameters for inserting a download.
#[derive(Debug, Clone)]
pub struct NewDownload {
    /// Original URL.
    pub url: String,
    /// Destination directory.
    pub save_path: String,
    /// Queue (defaults to the default queue).
    pub queue_id: Option<String>,
    /// Category.
    pub category_id: Option<String>,
    /// File name override.
    pub filename: Option<String>,
    /// Referer.
    pub referer: Option<String>,
    /// Extra headers JSON.
    pub headers_json: Option<String>,
    /// Cookies keychain reference.
    pub cookies_ref: Option<String>,
    /// Priority (higher first).
    pub priority: i64,
    /// Connections (0 = use settings default at insert time by caller).
    pub connections: i64,
    /// Speed limit bytes/sec (0 = none).
    pub speed_limit_bps: i64,
    /// Expected checksum.
    pub checksum_expected: Option<String>,
    /// Source kind.
    pub source: String,
    /// Private-mode download (see `DownloadRow::private`).
    pub private: bool,
}

impl NewDownload {
    /// Creates a direct download with engine-matching defaults.
    pub fn direct(url: impl Into<String>, save_path: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            save_path: save_path.into(),
            queue_id: None,
            category_id: None,
            filename: None,
            referer: None,
            headers_json: None,
            cookies_ref: None,
            priority: 0,
            connections: 4,
            speed_limit_bps: 0,
            checksum_expected: None,
            source: "direct".to_owned(),
            private: false,
        }
    }
}

/// Bounded restart inputs only, never proof that any file or piece is valid.
/// Priorities are 0=skip, 1=normal, 2=high. Consumers must revalidate the
/// metainfo, trackers, priorities and path and recheck storage before starting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentResumeRecord {
    /// Exact v1 metainfo bytes, including its original info dictionary.
    pub metainfo: Vec<u8>,
    /// Hash recorded when the torrent was accepted. None indicates a legacy
    /// v8 record which must not be automatically restored.
    pub expected_infohash: Option<[u8; 20]>,
    /// Additional tracker URLs supplied by a magnet or added while paused.
    pub magnet_trackers: Vec<String>,
    /// One priority per metainfo file, in metadata order.
    pub priorities: Vec<u8>,
    /// Sequential request preference (not a guarantee of completion order).
    pub sequential: bool,
    /// Per-torrent bytes per second; zero is unlimited.
    pub download_limit_bps: u64,
    /// Per-torrent bytes per second; zero is unlimited.
    pub upload_limit_bps: u64,
}
impl TorrentResumeRecord {
    fn validate_bounds(&self) -> Result<()> {
        let tracker_bytes = self
            .magnet_trackers
            .iter()
            .try_fold(0usize, |n, s| n.checked_add(s.len()));
        if self.metainfo.is_empty()
            || self.metainfo.len() > 10 * 1024 * 1024
            || self.magnet_trackers.len() > 64
            || tracker_bytes.is_none_or(|n| n > 64 * 1024)
            || self.priorities.is_empty()
            || self.priorities.len() > 100_000
            || self.priorities.iter().any(|p| *p > 2)
            || !self.priorities.iter().any(|p| *p != 0)
            || self.download_limit_bps > 1_000_000_000
            || self.upload_limit_bps > 1_000_000_000
        {
            return Err(StoreError::Invalid(
                "invalid torrent resume record bounds".into(),
            ));
        }
        Ok(())
    }
}

/// Filter/sort/page for [`Store::list_downloads`]. Queue order is
/// priority DESC, position ASC, created_at ASC (docs/03 queue manager).
#[derive(Debug, Clone, Default)]
pub struct ListFilter {
    /// Only this state.
    pub state: Option<DownloadState>,
    /// Only this queue.
    pub queue_id: Option<String>,
    /// Only this category.
    pub category_id: Option<String>,
    /// Substring match on url/filename (LIKE).
    pub search: Option<String>,
    /// Rows to skip.
    pub offset: i64,
    /// Max rows (<=0 means 100).
    pub limit: i64,
}

/// Durable stop intent for an active download, written before signaling its engine.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PendingStop {
    /// No requested stop.
    None,
    /// A closed schedule requested a pause.
    SchedulerPause,
    /// The user requested a pause.
    UserPause,
    /// The user requested cancellation.
    UserCancel,
}

impl PendingStop {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SchedulerPause => "scheduler_pause",
            Self::UserPause => "user_pause",
            Self::UserCancel => "user_cancel",
        }
    }
}

/// One row of the `segments` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SegmentRow {
    /// Owning download.
    pub download_id: String,
    /// Segment index within the download.
    pub idx: i64,
    /// Inclusive start offset.
    pub start: i64,
    /// Exclusive end offset.
    pub end: i64,
    /// Bytes downloaded within the segment.
    pub downloaded: i64,
}

/// One row of the `queues` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueueRow {
    /// Primary key.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Max simultaneous downloads in this queue (0 = global limit only).
    pub parallel_limit: i64,
    /// Shared direct-download rate in bytes/sec (0 = unlimited).
    pub speed_limit_bps: i64,
    /// Creation time (unix ms).
    pub created_at: i64,
}

/// One row of the `categories` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CategoryRow {
    /// Primary key.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Default save path for this category.
    pub save_path: Option<String>,
    /// Creation time (unix ms).
    pub created_at: i64,
}

/// One row of the `rules` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuleRow {
    /// Primary key.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Pattern kind tag (`host_suffix`, `host_contains`, `url_contains`, `extension`).
    pub pattern_type: String,
    /// Pattern text.
    pub pattern: String,
    /// Category to assign on match.
    pub category_id: Option<String>,
    /// Queue to assign on match.
    pub queue_id: Option<String>,
    /// Connections override on match.
    pub connections: Option<i64>,
    /// Speed-limit override on match.
    pub speed_limit_bps: Option<i64>,
    /// Whether the rule is active.
    pub enabled: bool,
    /// Match order (lower first).
    pub position: i64,
    /// Creation time (unix ms).
    pub created_at: i64,
}

/// One row of the `sites` table (Site Manager basics, docs/03).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SiteRow {
    /// Primary key.
    pub id: String,
    /// Exact host (lowercase).
    pub host: String,
    /// Category for this host.
    pub category_id: Option<String>,
    /// Queue for this host.
    pub queue_id: Option<String>,
    /// Referer to send for this host.
    pub referer: Option<String>,
    /// User-Agent override for this host.
    pub user_agent: Option<String>,
    /// Proxy for this host.
    pub proxy_id: Option<String>,
    /// Connections override.
    pub connections: Option<i64>,
    /// Speed-limit override.
    pub speed_limit_bps: Option<i64>,
    /// Creation time (unix ms).
    pub created_at: i64,
    /// Last update time (unix ms).
    pub updated_at: i64,
}

/// One row of the `proxies` table. Passwords are keychain references
/// only (docs/02 section 8).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProxyRow {
    /// Primary key.
    pub id: String,
    /// Display name.
    pub name: String,
    /// `http` or `socks5`.
    pub scheme: String,
    /// Proxy host.
    pub host: String,
    /// Proxy port.
    pub port: i64,
    /// Username, if any.
    pub username: Option<String>,
    /// Keychain reference for the password.
    pub password_ref: Option<String>,
    /// Whether the proxy is active.
    pub enabled: bool,
    /// Creation time (unix ms).
    pub created_at: i64,
}

/// One history entry (FTS5-backed, docs/03).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryRow {
    /// Downloaded URL.
    pub url: String,
    /// File name.
    pub filename: String,
    /// Originating download id.
    pub download_id: String,
    /// File size when known.
    pub size: Option<i64>,
    /// Completion time (unix ms).
    pub completed_at: i64,
}

const MIGRATION_1: &str = "
CREATE TABLE queues (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  parallel_limit INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE TABLE categories (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  save_path TEXT,
  created_at INTEGER NOT NULL
);
CREATE TABLE downloads (
  id TEXT PRIMARY KEY,
  url TEXT NOT NULL,
  final_url TEXT,
  referer TEXT,
  headers_json TEXT,
  cookies_ref TEXT,
  save_path TEXT NOT NULL,
  filename TEXT,
  size INTEGER,
  downloaded INTEGER NOT NULL DEFAULT 0,
  state TEXT NOT NULL DEFAULT 'queued',
  error_json TEXT,
  category_id TEXT REFERENCES categories(id) ON DELETE SET NULL,
  queue_id TEXT NOT NULL REFERENCES queues(id),
  priority INTEGER NOT NULL DEFAULT 0,
  position INTEGER NOT NULL DEFAULT 0,
  checksum_expected TEXT,
  checksum_actual TEXT,
  source TEXT NOT NULL DEFAULT 'direct',
  etag TEXT,
  last_modified TEXT,
  connections INTEGER NOT NULL DEFAULT 4,
  speed_limit_bps INTEGER NOT NULL DEFAULT 0,
  auto_start INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX idx_downloads_queue ON downloads(queue_id, priority DESC, position ASC, created_at ASC);
CREATE INDEX idx_downloads_state ON downloads(state);
CREATE TABLE segments (
  download_id TEXT NOT NULL REFERENCES downloads(id) ON DELETE CASCADE,
  idx INTEGER NOT NULL,
  start INTEGER NOT NULL,
  end INTEGER NOT NULL,
  downloaded INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (download_id, idx)
);
CREATE TABLE rules (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  pattern_type TEXT NOT NULL,
  pattern TEXT NOT NULL,
  category_id TEXT REFERENCES categories(id) ON DELETE SET NULL,
  queue_id TEXT REFERENCES queues(id) ON DELETE SET NULL,
  connections INTEGER,
  speed_limit_bps INTEGER,
  enabled INTEGER NOT NULL DEFAULT 1,
  position INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE TABLE sites (
  id TEXT PRIMARY KEY,
  host TEXT NOT NULL UNIQUE,
  category_id TEXT REFERENCES categories(id) ON DELETE SET NULL,
  queue_id TEXT REFERENCES queues(id) ON DELETE SET NULL,
  referer TEXT,
  user_agent TEXT,
  proxy_id TEXT,
  connections INTEGER,
  speed_limit_bps INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE proxies (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  scheme TEXT NOT NULL,
  host TEXT NOT NULL,
  port INTEGER NOT NULL,
  username TEXT,
  password_ref TEXT,
  enabled INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL
);
CREATE TABLE settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE media_jobs (
  id TEXT PRIMARY KEY,
  download_id TEXT,
  kind TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'queued',
  created_at INTEGER NOT NULL
);
CREATE TABLE components (
  name TEXT PRIMARY KEY,
  version TEXT,
  path TEXT,
  updated_at INTEGER
);
CREATE VIRTUAL TABLE history USING fts5(
  url,
  filename,
  download_id UNINDEXED,
  size UNINDEXED,
  completed_at UNINDEXED
);
";

const MIGRATION_2: &str = "
CREATE TABLE schedule_windows (
  id TEXT PRIMARY KEY,
  queue_id TEXT REFERENCES queues(id) ON DELETE CASCADE,
  start_minute INTEGER NOT NULL CHECK(start_minute >= 0 AND start_minute < 10080),
  duration_minutes INTEGER NOT NULL CHECK(duration_minutes >= 1 AND duration_minutes <= 10080),
  enabled INTEGER NOT NULL CHECK(enabled IN (0, 1)),
  created_at INTEGER NOT NULL
);
CREATE INDEX schedule_windows_queue ON schedule_windows(queue_id);
";
const MIGRATION_3: &str = "
ALTER TABLE queues ADD COLUMN speed_limit_bps INTEGER NOT NULL DEFAULT 0
  CHECK(speed_limit_bps >= 0 AND speed_limit_bps <= 1000000000000);
";
const MIGRATION_4: &str = "
CREATE TABLE bandwidth_profiles (
 id TEXT PRIMARY KEY,
 name TEXT NOT NULL UNIQUE,
 speed_limit_bps INTEGER NOT NULL CHECK(speed_limit_bps >= 0 AND speed_limit_bps <= 1000000000000),
 created_at INTEGER NOT NULL
);
CREATE TABLE bandwidth_windows (
 id TEXT PRIMARY KEY,
 queue_id TEXT REFERENCES queues(id) ON DELETE CASCADE,
 profile_id TEXT NOT NULL REFERENCES bandwidth_profiles(id) ON DELETE RESTRICT,
 start_minute INTEGER NOT NULL CHECK(start_minute >= 0 AND start_minute < 10080),
 duration_minutes INTEGER NOT NULL CHECK(duration_minutes >= 1 AND duration_minutes <= 10080),
 enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
 created_at INTEGER NOT NULL
);
CREATE INDEX bandwidth_windows_queue ON bandwidth_windows(queue_id);
";
const MIGRATION_5: &str = "
ALTER TABLE downloads ADD COLUMN pause_reason TEXT NOT NULL DEFAULT 'none'
  CHECK(pause_reason IN ('none', 'user', 'scheduler'));
ALTER TABLE downloads ADD COLUMN manual_start INTEGER NOT NULL DEFAULT 0
  CHECK(manual_start IN (0, 1));
ALTER TABLE downloads ADD COLUMN generation INTEGER NOT NULL DEFAULT 0
  CHECK(generation >= 0);
UPDATE downloads SET pause_reason = 'user' WHERE state = 'paused';
";
const MIGRATION_6: &str = "
ALTER TABLE downloads ADD COLUMN pending_stop TEXT NOT NULL DEFAULT 'none'
  CHECK(pending_stop IN ('none','scheduler_pause','user_pause','user_cancel'));
";
const MIGRATION_7: &str = "
ALTER TABLE downloads ADD COLUMN run_id TEXT;
";
// An opaque restart record, not a piece-validity journal. The backend must
// revalidate all fields and recheck files before trusting or using a record.
const MIGRATION_8: &str = "
CREATE TABLE torrent_resume (
  download_id TEXT PRIMARY KEY REFERENCES downloads(id) ON DELETE CASCADE,
  metainfo BLOB NOT NULL CHECK(length(metainfo) > 0 AND length(metainfo) <= 10485760),
  magnet_trackers_json TEXT NOT NULL,
  priorities BLOB NOT NULL CHECK(length(priorities) > 0 AND length(priorities) <= 100000),
  download_limit_bps INTEGER NOT NULL CHECK(download_limit_bps >= 0 AND download_limit_bps <= 1000000000),
  upload_limit_bps INTEGER NOT NULL CHECK(upload_limit_bps >= 0 AND upload_limit_bps <= 1000000000)
);
";
// Existing v8 records intentionally remain NULL; never invent an identity.
const MIGRATION_9: &str = "
ALTER TABLE torrent_resume ADD COLUMN expected_infohash BLOB
  CHECK(expected_infohash IS NULL OR (typeof(expected_infohash)='blob' AND length(expected_infohash)=20));
";
// Existing records use the old non-sequential default.
const MIGRATION_10: &str = "
ALTER TABLE torrent_resume ADD COLUMN sequential INTEGER NOT NULL DEFAULT 0
  CHECK(typeof(sequential)='integer' AND sequential IN (0,1));
";
// Integrity triggers for the migration-1 tables that shipped without
// CHECK constraints (C42). Triggers enforce the invariants on new writes
// without a risky table rebuild; existing corrupt rows stay readable and
// are quarantined by map_download. Also enforces sites.proxy_id
// referential integrity (C45), which has no FK in migration 1.
const MIGRATION_11: &str = "
CREATE TRIGGER trg_downloads_valid_insert BEFORE INSERT ON downloads
WHEN NEW.state NOT IN ('queued','probing','downloading','paused','merging','verifying','completed','failed','cancelled')
  OR NEW.downloaded < 0 OR (NEW.size IS NOT NULL AND NEW.size < 0)
  OR NEW.connections < 0 OR NEW.connections > 32 OR NEW.speed_limit_bps < 0
  OR NEW.auto_start NOT IN (0,1)
BEGIN SELECT RAISE(ABORT, 'invalid downloads row'); END;
CREATE TRIGGER trg_downloads_valid_update BEFORE UPDATE ON downloads
WHEN NEW.state NOT IN ('queued','probing','downloading','paused','merging','verifying','completed','failed','cancelled')
  OR NEW.downloaded < 0 OR (NEW.size IS NOT NULL AND NEW.size < 0)
  OR NEW.connections < 0 OR NEW.connections > 32 OR NEW.speed_limit_bps < 0
  OR NEW.auto_start NOT IN (0,1)
BEGIN SELECT RAISE(ABORT, 'invalid downloads row'); END;
CREATE TRIGGER trg_queues_valid_insert BEFORE INSERT ON queues
WHEN NEW.parallel_limit < 0 OR length(trim(NEW.name)) = 0
BEGIN SELECT RAISE(ABORT, 'invalid queues row'); END;
CREATE TRIGGER trg_queues_valid_update BEFORE UPDATE ON queues
WHEN NEW.parallel_limit < 0 OR length(trim(NEW.name)) = 0
BEGIN SELECT RAISE(ABORT, 'invalid queues row'); END;
CREATE TRIGGER trg_proxies_valid_insert BEFORE INSERT ON proxies
WHEN NEW.port < 1 OR NEW.port > 65535 OR NEW.scheme NOT IN ('http','socks5')
  OR NEW.enabled NOT IN (0,1)
BEGIN SELECT RAISE(ABORT, 'invalid proxies row'); END;
CREATE TRIGGER trg_proxies_valid_update BEFORE UPDATE ON proxies
WHEN NEW.port < 1 OR NEW.port > 65535 OR NEW.scheme NOT IN ('http','socks5')
  OR NEW.enabled NOT IN (0,1)
BEGIN SELECT RAISE(ABORT, 'invalid proxies row'); END;
CREATE TRIGGER trg_segments_valid_insert BEFORE INSERT ON segments
WHEN NEW.idx < 0 OR NEW.start < 0 OR NEW.end <= NEW.start
  OR NEW.downloaded < 0 OR NEW.downloaded > NEW.end - NEW.start
BEGIN SELECT RAISE(ABORT, 'invalid segments row'); END;
CREATE TRIGGER trg_sites_proxy_insert BEFORE INSERT ON sites
WHEN NEW.proxy_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM proxies WHERE id = NEW.proxy_id)
BEGIN SELECT RAISE(ABORT, 'sites.proxy_id references a missing proxy'); END;
CREATE TRIGGER trg_sites_proxy_update BEFORE UPDATE ON sites
WHEN NEW.proxy_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM proxies WHERE id = NEW.proxy_id)
BEGIN SELECT RAISE(ABORT, 'sites.proxy_id references a missing proxy'); END;
CREATE TRIGGER trg_proxies_delete_null_sites AFTER DELETE ON proxies
BEGIN UPDATE sites SET proxy_id = NULL WHERE proxy_id = OLD.id; END;
";

// Private-mode flag: excluded from history / non-desktop listings.
const MIGRATION_12: &str = "
ALTER TABLE downloads ADD COLUMN private INTEGER NOT NULL DEFAULT 0
  CHECK(private IN (0, 1));
";

const MIGRATIONS: &[&str] = &[
    MIGRATION_1,
    MIGRATION_2,
    MIGRATION_3,
    MIGRATION_4,
    MIGRATION_5,
    MIGRATION_6,
    MIGRATION_7,
    MIGRATION_8,
    MIGRATION_9,
    MIGRATION_10,
    MIGRATION_11,
    MIGRATION_12,
];

/// Persisted weekly start window. None for queue_id means global scope.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduleWindowRow {
    /// Identifier.
    pub id: String,
    /// Queue scope; None is global scope.
    pub queue_id: Option<String>,
    /// Local wall-clock weekly interval.
    pub window: dm_core::schedule::WeeklyWindow,
    /// Whether enabled.
    pub enabled: bool,
    /// Creation time in Unix milliseconds.
    pub created_at: i64,
}

/// Named direct-download bandwidth limit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BandwidthProfile {
    /// Identifier.
    pub id: String,
    /// User-visible name.
    pub name: String,
    /// Limit in bytes per second; zero means unlimited.
    pub speed_limit_bps: i64,
    /// Creation time in Unix milliseconds.
    pub created_at: i64,
}

/// Weekly application of a profile to a global or queue scope.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BandwidthWindow {
    /// Identifier.
    pub id: String,
    /// Queue ID, or None for global.
    pub queue_id: Option<String>,
    /// Profile identifier.
    pub profile_id: String,
    /// Profile name for display.
    pub profile_name: String,
    /// Profile limit in bytes per second.
    pub speed_limit_bps: i64,
    /// Weekly local-time interval.
    pub window: dm_core::schedule::WeeklyWindow,
    /// Whether enabled.
    pub enabled: bool,
    /// Creation time in Unix milliseconds.
    pub created_at: i64,
}

/// SQLite store. One connection, WAL mode; the queue manager in dm-api
/// serializes access with a mutex.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens (creating if needed) the database at `path`, applies pending
    /// migrations and ensures a default queue exists.
    pub fn open(path: &Path) -> Result<Self> {
        // The DB can hold signed URLs and header JSON: owner-only.
        // Pre-create with 0600 (create_new, never following a
        // planted symlink) so there is no window where SQLite has
        // created it with default permissions and we chmod after;
        // an existing file is tightened before SQLite writes to it.
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(invalid(
                    "database path is a symbolic link; refusing to open it",
                ));
            }
            Ok(_) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                // A concurrent creator winning the race is fine; the
                // symlink check above ran first either way.
                match opts.open(path) {
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(StoreError::Io(e)),
                }
            }
            Err(e) => return Err(StoreError::Io(e)),
        }
        // No CREATE flag: the file exists by now, and opening a
        // foreign database must not create sidecars for it.
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let store = Self::init(conn)?;
        // WAL sidecars hold the same signed URLs/headers as the main
        // file; keep them owner-only too (they are created by init).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for suffix in ["-wal", "-shm"] {
                let mut sidecar = path.as_os_str().to_owned();
                sidecar.push(suffix);
                let _ = std::fs::set_permissions(
                    std::path::PathBuf::from(sidecar),
                    std::fs::Permissions::from_mode(0o600),
                );
            }
        }
        Ok(store)
    }

    /// Opens an in-memory database (tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        // Identity checks run BEFORE any mutating pragma: setting
        // journal_mode=WAL on a foreign database would modify it
        // (and create -wal/-shm sidecars) before we refuse it.
        conn.execute_batch("PRAGMA busy_timeout=5000;")?;
        // Refuse foreign/corrupt databases with a clear error instead of
        // adopting them or failing later per-query (C41).
        let app_id: i64 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        const GETRIX_APP_ID: i64 = 0x4745_5452; // "GETR"
        if app_id != 0 && app_id != GETRIX_APP_ID {
            return Err(invalid("database belongs to another application"));
        }
        // quick_check reports one row per problem; reading only the
        // first could miss corruption reported after an "ok"-looking
        // prefix row, so require every row to be exactly "ok".
        let checks: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA quick_check")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if checks.iter().any(|c| c != "ok") || checks.is_empty() {
            return Err(invalid(
                "the Getrix database failed its integrity check; restore a                  backup, or move the database file aside to start fresh                  (downloaded files are not deleted)",
            ));
        }
        let user_version: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version > SCHEMA_VERSION {
            return Err(StoreError::Invalid(format!(
                "database schema v{user_version} is newer than supported v{SCHEMA_VERSION}"
            )));
        }
        if user_version == 0 && app_id == 0 {
            let tables: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )?;
            if tables > 0 {
                return Err(invalid(
                    "database has tables but no Getrix schema version; refusing to adopt it",
                ));
            }
        }
        // Ours (or a fresh/legacy database): now apply the
        // mutating pragmas and stamp the application id.
        conn.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; \
             PRAGMA synchronous=FULL;",
        )?;
        conn.pragma_update(None, "application_id", GETRIX_APP_ID)?;
        let mut store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    /// Current `user_version` pragma.
    pub fn schema_version(&self) -> Result<u32> {
        let v: u32 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        Ok(v)
    }

    fn migrate(&mut self) -> Result<()> {
        // One immediate transaction for version-check + migrations +
        // default queue, so concurrent first opens cannot both migrate
        // or both insert a Main queue (C41).
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let current = self.schema_version()?;
        if current > SCHEMA_VERSION {
            return Err(StoreError::Invalid(format!(
                "database schema v{current} is newer than supported v{SCHEMA_VERSION}"
            )));
        }
        for v in (current + 1)..=SCHEMA_VERSION {
            let sql = MIGRATIONS[(v - 1) as usize];
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", v)?;
        }
        self.ensure_default_queue()?;
        tx.commit()?;
        Ok(())
    }

    fn ensure_default_queue(&self) -> Result<()> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM queues", [], |r| r.get(0))?;
        if n == 0 {
            self.conn.execute(
                "INSERT INTO queues(id, name, parallel_limit, created_at) VALUES (?1, 'Main', 0, ?2)",
                params![new_id("queue"), now_ms()],
            )?;
        }
        Ok(())
    }

    /// Id of the default (oldest) queue.
    pub fn default_queue_id(&self) -> Result<String> {
        let id: String = self.conn.query_row(
            "SELECT id FROM queues ORDER BY created_at ASC, rowid ASC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    // ---- downloads ----------------------------------------------------

    /// Inserts a download in `queued` state and returns the full row.
    pub fn insert_download(&self, nd: &NewDownload) -> Result<DownloadRow> {
        // Validate at the store boundary so invalid values fail at add
        // time, not inside the engine at start time (C39).
        if nd.url.trim().is_empty() || nd.save_path.trim().is_empty() {
            return Err(invalid("url and save_path must not be empty"));
        }
        match nd.source.as_str() {
            "direct" | "ytdlp" | "grabber" => {
                if !dm_core::scheme_accepted(&nd.url) {
                    return Err(invalid("url scheme is not accepted"));
                }
            }
            "torrent" => {
                if !(nd.url.starts_with("magnet:?") || nd.url.starts_with("torrent:")) {
                    return Err(invalid("torrent url must be a magnet or torrent reference"));
                }
            }
            _ => return Err(invalid(format!("unknown source: {}", nd.source))),
        }
        if nd.connections != 0 {
            validate_connections(Some(nd.connections))?;
        }
        validate_speed(Some(nd.speed_limit_bps))?;
        if let Some(headers) = &nd.headers_json {
            let parsed: serde_json::Value = serde_json::from_str(headers)
                .map_err(|_| invalid("headers_json must be a JSON object"))?;
            let object = parsed
                .as_object()
                .ok_or_else(|| invalid("headers_json must be a JSON object"))?;
            if object.values().any(|v| !v.is_string()) {
                return Err(invalid("headers_json values must be strings"));
            }
        }
        // Position allocation + insert atomically (C39), unless the
        // caller already holds a transaction (torrent staging).
        let tx = if self.conn.is_autocommit() {
            Some(rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )?)
        } else {
            None
        };
        let id = new_id("dl");
        let queue_id = match &nd.queue_id {
            Some(q) => q.clone(),
            None => self.default_queue_id()?,
        };
        let now = now_ms();
        let position = self.next_position(&queue_id)?;
        self.conn.execute(
            "INSERT INTO downloads(id, url, save_path, filename, referer, headers_json, \
             cookies_ref, state, category_id, queue_id, priority, position, \
             checksum_expected, source, connections, speed_limit_bps, auto_start, \
             created_at, updated_at, private) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'queued', ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 1, ?16, ?16, ?17)",
            params![
                id,
                nd.url,
                nd.save_path,
                nd.filename,
                nd.referer,
                nd.headers_json,
                nd.cookies_ref,
                nd.category_id,
                queue_id,
                nd.priority,
                position,
                nd.checksum_expected,
                nd.source,
                nd.connections,
                nd.speed_limit_bps,
                now,
                nd.private,
            ],
        )?;
        let row = self
            .get_download(&id)?
            .ok_or_else(|| StoreError::NotFound(id.clone()))?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(row)
    }

    /// Atomically create a torrent download and its bounded restart record.
    /// The new row is user-paused and cannot auto-start. This does not start
    /// a torrent or validate the metainfo itself.
    pub fn insert_torrent_download(
        &self,
        nd: &NewDownload,
        record: &TorrentResumeRecord,
    ) -> Result<DownloadRow> {
        if nd.source != "torrent" {
            return Err(StoreError::Invalid("source must be torrent".into()));
        }
        record.validate_bounds()?;
        let tx = self.conn.unchecked_transaction()?;
        let row = self.insert_download(nd)?;
        // Torrent dispatch is not integrated into the queue manager yet.
        // A staged job is user-paused, not a permanently queued row that
        // would prevent the when-done countdown from observing an idle queue.
        self.conn.execute(
            "UPDATE downloads SET auto_start=0, state='paused', pause_reason='user' WHERE id=?1",
            params![row.id],
        )?;
        self.save_torrent_resume(&row.id, record)?;
        let row = self
            .get_download(&row.id)?
            .ok_or_else(|| StoreError::NotFound(row.id.clone()))?;
        tx.commit()?;
        Ok(row)
    }

    /// Atomically queue a previously staged or user-paused torrent. The caller
    /// must ensure its managed storage exists and serialize lifecycle changes.
    /// A stale generation returns None rather than overriding a newer pause.
    pub fn queue_torrent(&self, id: &str, expected_generation: i64) -> Result<Option<DownloadRow>> {
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation != expected_generation {
            return Ok(None);
        }
        if row.source != "torrent"
            || row.state != DownloadState::Paused
            || expected_generation == i64::MAX
        {
            return Err(StoreError::Invalid(
                "queue requires a paused torrent and valid generation".into(),
            ));
        }
        let count = self.conn.execute(
            "UPDATE downloads SET auto_start=1, state='queued', pause_reason='none', pending_stop='none', error_json=NULL, generation=generation+1, updated_at=?1 WHERE id=?2 AND generation=?3 AND source='torrent' AND state='paused' AND EXISTS (SELECT 1 FROM torrent_resume WHERE download_id=?2)",
            params![now_ms(), id, expected_generation],
        )?;
        if count == 0 {
            return Ok(None);
        }
        self.get_download(id)
    }

    /// Atomically record a managed torrent dispatch/engine failure. The
    /// caller must establish that no unaccounted transfer remains active.
    pub fn fail_torrent(
        &self,
        id: &str,
        expected_generation: i64,
        error: &DmError,
    ) -> Result<Option<DownloadRow>> {
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation != expected_generation {
            return Ok(None);
        }
        if row.source != "torrent"
            || !matches!(
                row.state,
                DownloadState::Queued | DownloadState::Downloading
            )
            || expected_generation == i64::MAX
        {
            return Err(StoreError::Invalid(
                "failure requires a queued or active torrent".into(),
            ));
        }
        let encoded =
            serde_json::to_string(error).map_err(|e| StoreError::Invalid(e.to_string()))?;
        let n = self.conn.execute("UPDATE downloads SET state='failed', pause_reason='none', pending_stop='none', error_json=?1, generation=generation+1, updated_at=?2 WHERE id=?3 AND generation=?4 AND source='torrent' AND state IN ('queued','downloading')", params![encoded, now_ms(), id, expected_generation])?;
        if n == 0 {
            return Ok(None);
        }
        self.get_download(id)
    }

    /// Atomically replace the inputs for a previously created torrent row.
    /// Revalidate the contents with dm-torrent before use; this layer only
    /// enforces size and representation bounds.
    pub fn save_torrent_resume(&self, id: &str, record: &TorrentResumeRecord) -> Result<()> {
        record.validate_bounds()?;
        let expected_hash = record
            .expected_infohash
            .ok_or_else(|| StoreError::Invalid("missing recorded torrent infohash".into()))?;
        let trackers = serde_json::to_string(&record.magnet_trackers)
            .map_err(|_| StoreError::Invalid("invalid tracker record".into()))?;
        let changed = self.conn.execute(
            "INSERT INTO torrent_resume(download_id,metainfo,magnet_trackers_json,priorities,download_limit_bps,upload_limit_bps,expected_infohash,sequential)
             SELECT id,?2,?3,?4,?5,?6,?7,?8 FROM downloads WHERE id=?1 AND source='torrent'
             ON CONFLICT(download_id) DO UPDATE SET metainfo=excluded.metainfo,
             magnet_trackers_json=excluded.magnet_trackers_json, priorities=excluded.priorities,
             download_limit_bps=excluded.download_limit_bps, upload_limit_bps=excluded.upload_limit_bps,
             expected_infohash=excluded.expected_infohash, sequential=excluded.sequential",
            params![id, record.metainfo, trackers, record.priorities, record.download_limit_bps as i64, record.upload_limit_bps as i64, expected_hash.as_slice(), record.sequential as i64],
        )?;
        if changed == 0 {
            return Err(StoreError::Invalid("torrent download not found".into()));
        }
        Ok(())
    }

    /// Read bounded restart inputs. None means no record, not an empty torrent.
    /// A corrupt or tampered record must never be treated as verified data.
    pub fn torrent_resume(&self, id: &str) -> Result<Option<TorrentResumeRecord>> {
        type BoundedRecord = (
            Option<Vec<u8>>,
            Option<String>,
            Option<Vec<u8>>,
            i64,
            i64,
            Option<Vec<u8>>,
            i64,
        );
        // CASE bounds each field inside SQLite before copying bytes to Rust,
        // even if a database was tampered with or has lost its constraints.
        let row: Option<BoundedRecord> = self.conn.query_row(
            "SELECT CASE WHEN length(metainfo) BETWEEN 1 AND 10485760 THEN metainfo END,
             CASE WHEN length(CAST(magnet_trackers_json AS BLOB)) <= 394240 THEN magnet_trackers_json END,
             CASE WHEN length(priorities) BETWEEN 1 AND 100000 THEN priorities END,
             download_limit_bps,upload_limit_bps,
             CASE WHEN expected_infohash IS NULL THEN NULL
                  WHEN typeof(expected_infohash)='blob' AND length(expected_infohash)=20 THEN expected_infohash
                  ELSE x'' END,
             CASE WHEN typeof(sequential)='integer' AND sequential IN (0,1) THEN sequential ELSE -1 END
             FROM torrent_resume WHERE download_id=?1",
            params![id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)),
        ).optional()?;
        let Some((metainfo, trackers, priorities, download, upload, expected, sequential)) = row
        else {
            return Ok(None);
        };
        let expected_infohash = expected
            .map(|hash| {
                hash.try_into()
                    .map_err(|_| StoreError::Invalid("invalid recorded torrent infohash".into()))
            })
            .transpose()?;
        let metainfo =
            metainfo.ok_or_else(|| StoreError::Invalid("metainfo record too large".into()))?;
        let trackers =
            trackers.ok_or_else(|| StoreError::Invalid("tracker record too large".into()))?;
        let priorities =
            priorities.ok_or_else(|| StoreError::Invalid("priority record too large".into()))?;
        let record = TorrentResumeRecord {
            metainfo,
            expected_infohash,
            magnet_trackers: serde_json::from_str(&trackers)
                .map_err(|_| StoreError::Invalid("invalid tracker record".into()))?,
            priorities,
            sequential: match sequential {
                0 => false,
                1 => true,
                _ => return Err(StoreError::Invalid("invalid sequential preference".into())),
            },
            download_limit_bps: u64::try_from(download)
                .map_err(|_| StoreError::Invalid("invalid download limit".into()))?,
            upload_limit_bps: u64::try_from(upload)
                .map_err(|_| StoreError::Invalid("invalid upload limit".into()))?,
        };
        record.validate_bounds()?;
        Ok(Some(record))
    }

    /// Snapshot a download and its optional torrent restart record together.
    /// A read transaction prevents a concurrent database writer from mixing
    /// the path of one revision with the metadata of another revision.
    pub fn torrent_resume_snapshot(
        &self,
        id: &str,
    ) -> Result<Option<(DownloadRow, Option<TorrentResumeRecord>)>> {
        let tx = self.conn.unchecked_transaction()?;
        let row = self.get_download(id)?;
        let record = if row.is_some() {
            self.torrent_resume(id)?
        } else {
            None
        };
        tx.commit()?;
        Ok(row.map(|row| (row, record)))
    }

    /// Fetches one download by id.
    pub fn get_download(&self, id: &str) -> Result<Option<DownloadRow>> {
        let row = self.conn.query_row(
            "SELECT id, url, final_url, referer, headers_json, cookies_ref, save_path, \
             filename, size, downloaded, state, error_json, category_id, queue_id, \
             priority, position, checksum_expected, checksum_actual, source, etag, \
             last_modified, connections, speed_limit_bps, auto_start, created_at, updated_at, \
             pause_reason, manual_start, generation, pending_stop, run_id, private FROM downloads WHERE id = ?1",
            params![id],
            map_download,
        );
        match row {
            Ok(r) => Ok(Some(r)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Lists downloads in queue order (priority DESC, position ASC,
    /// created_at ASC), filtered and paged.
    pub fn list_downloads(&self, filter: &ListFilter) -> Result<Vec<DownloadRow>> {
        let limit = if filter.limit <= 0 {
            100
        } else {
            filter.limit.min(1000)
        };
        let mut sql = String::from(
            "SELECT id, url, final_url, referer, headers_json, cookies_ref, save_path, \
             filename, size, downloaded, state, error_json, category_id, queue_id, \
             priority, position, checksum_expected, checksum_actual, source, etag, \
             last_modified, connections, speed_limit_bps, auto_start, created_at, updated_at, \
             pause_reason, manual_start, generation, pending_stop, run_id, private FROM downloads WHERE 1=1",
        );
        let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        if let Some(state) = filter.state {
            sql.push_str(" AND state = ?");
            args.push(Box::new(state.as_str().to_owned()));
        }
        if let Some(q) = &filter.queue_id {
            sql.push_str(" AND queue_id = ?");
            args.push(Box::new(q.clone()));
        }
        if let Some(c) = &filter.category_id {
            sql.push_str(" AND category_id = ?");
            args.push(Box::new(c.clone()));
        }
        if let Some(s) = &filter.search {
            sql.push_str(" AND (url LIKE ? ESCAPE '\\' OR filename LIKE ? ESCAPE '\\')");
            let like = format!("%{}%", escape_like(s));
            args.push(Box::new(like.clone()));
            args.push(Box::new(like));
        }
        sql.push_str(
            " ORDER BY priority DESC, position ASC, created_at ASC, id ASC LIMIT ? OFFSET ?",
        );
        args.push(Box::new(limit));
        args.push(Box::new(filter.offset.max(0)));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), map_download)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Whether a schedule-paused transfer remains outstanding. Unlike a user
    /// pause, this is future automatic work and must inhibit idle actions.
    pub fn has_scheduler_paused_downloads(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM downloads WHERE state = 'paused' AND pause_reason = 'scheduler')",
            [],
            |row| row.get(0),
        )?)
    }

    /// Whether an interrupted publication needs user review before when-done.
    pub fn has_unconfirmed_completions(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM downloads WHERE state = 'failed' AND json_valid(error_json) AND json_extract(error_json, '$.code') = 'completion_unconfirmed')",
            [], |row| row.get(0),
        )?)
    }

    /// Total number of downloads matching a filter (ignores paging).
    pub fn count_downloads(&self, filter: &ListFilter) -> Result<i64> {
        let mut sql = String::from("SELECT COUNT(*) FROM downloads WHERE 1=1");
        let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        if let Some(state) = filter.state {
            sql.push_str(" AND state = ?");
            args.push(Box::new(state.as_str().to_owned()));
        }
        if let Some(q) = &filter.queue_id {
            sql.push_str(" AND queue_id = ?");
            args.push(Box::new(q.clone()));
        }
        if let Some(c) = &filter.category_id {
            sql.push_str(" AND category_id = ?");
            args.push(Box::new(c.clone()));
        }
        if let Some(s) = &filter.search {
            sql.push_str(" AND (url LIKE ? ESCAPE '\\' OR filename LIKE ? ESCAPE '\\')");
            let like = format!("%{}%", escape_like(s));
            args.push(Box::new(like.clone()));
            args.push(Box::new(like));
        }
        self.conn
            .query_row(&sql, rusqlite::params_from_iter(args.iter()), |r| r.get(0))
            .map_err(StoreError::from)
    }

    /// Next free position at the tail of a queue.
    pub fn next_position(&self, queue_id: &str) -> Result<i64> {
        let pos: Option<i64> = self.conn.query_row(
            "SELECT MAX(position) FROM downloads WHERE queue_id = ?1",
            params![queue_id],
            |r| r.get(0),
        )?;
        Ok(pos.unwrap_or(-1) + 1)
    }

    /// Moves a download to a new state, validating the transition
    /// (docs/02 section 5). Returns the updated row.
    pub fn update_state(&self, id: &str, to: DownloadState) -> Result<DownloadRow> {
        // Completion must go through commit_published_completion (which
        // records history and size atomically); this generic path must
        // not become a history-free route to `completed` (C37).
        if to == DownloadState::Completed {
            return Err(invalid(
                "completed must be committed via commit_published_completion",
            ));
        }
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation == i64::MAX {
            return Err(invalid("generation exhausted"));
        }
        if !can_transition(row.state, to) {
            return Err(StoreError::InvalidTransition {
                from: row.state.as_str().to_owned(),
                to: to.as_str().to_owned(),
            });
        }
        // Conditional on the generation/state we validated, so a racing
        // writer cannot be overwritten (e.g. paused over completed).
        let changed = self.conn.execute(
            "UPDATE downloads SET state = ?1, updated_at = ?2,
             pause_reason = CASE WHEN ?1 = 'paused' THEN CASE WHEN state = 'paused' THEN pause_reason ELSE 'user' END ELSE 'none' END,
             pending_stop = CASE WHEN ?1 IN ('probing', 'downloading') THEN pending_stop ELSE 'none' END,
             generation = generation + 1 WHERE id = ?3 AND generation = ?4 AND state = ?5",
            params![to.as_str(), now_ms(), id, row.generation, row.state.as_str()],
        )?;
        if changed == 0 {
            return match self.get_download(id)? {
                None => Err(StoreError::NotFound(id.to_owned())),
                Some(current) => Err(StoreError::InvalidTransition {
                    from: current.state.as_str().to_owned(),
                    to: to.as_str().to_owned(),
                }),
            };
        }
        self.get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))
    }

    /// Atomically compare the revision and update the lifecycle metadata.
    /// Returns `None` on a stale generation; missing IDs are errors. The
    /// reason must be absent outside `Paused`. Every successful update bumps
    /// the generation, including same-state changes.
    pub fn compare_and_set_download_state(
        &self,
        id: &str,
        expected_generation: i64,
        state: DownloadState,
        pause_reason: PauseReason,
        manual_start: bool,
    ) -> Result<Option<DownloadRow>> {
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation != expected_generation {
            return Ok(None);
        }
        if expected_generation == i64::MAX {
            return Err(StoreError::Invalid("generation exhausted".into()));
        }
        if state == DownloadState::Completed {
            return Err(invalid(
                "completed must be committed via commit_published_completion",
            ));
        }
        if (state == DownloadState::Paused) != (pause_reason != PauseReason::None) {
            return Err(StoreError::Invalid(
                "pause reason must be set exactly when paused".into(),
            ));
        }
        if !can_transition(row.state, state) {
            return Err(StoreError::InvalidTransition {
                from: row.state.as_str().into(),
                to: state.as_str().into(),
            });
        }
        let updated = self.conn.execute(
            "UPDATE downloads SET state = ?1, pause_reason = ?2, manual_start = ?3,
             pending_stop = CASE WHEN ?1 IN ('probing', 'downloading') THEN pending_stop ELSE 'none' END,
             generation = generation + 1, updated_at = ?4 WHERE id = ?5 AND generation = ?6",
            params![
                state.as_str(),
                pause_reason.as_str(),
                manual_start,
                now_ms(),
                id,
                expected_generation
            ],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_download(id)
    }

    /// Queue an explicit user retry and clear its old error in the same write.
    /// A failed write leaves the old state and ambiguity marker intact.
    pub fn queue_user_retry(
        &self,
        id: &str,
        expected_generation: i64,
    ) -> Result<Option<DownloadRow>> {
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation != expected_generation {
            return Ok(None);
        }
        if expected_generation == i64::MAX
            || !matches!(
                row.state,
                DownloadState::Paused | DownloadState::Failed | DownloadState::Cancelled
            )
        {
            return Err(StoreError::Invalid(
                "retry requires a stopped row and valid generation".into(),
            ));
        }
        let updated = self.conn.execute(
            "UPDATE downloads SET state = 'queued', pause_reason = 'none', pending_stop = 'none', error_json = NULL, generation = generation + 1, updated_at = ?1 WHERE id = ?2 AND generation = ?3 AND state IN ('paused', 'failed', 'cancelled')",
            params![now_ms(), id, expected_generation],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_download(id)
    }

    /// Begin a queued run and atomically allocate its fresh 128-bit random
    /// run identifier. Returns `None` if the expected generation is stale.
    /// IDs are generated from 128 bits of SQLite randomness per run.
    pub fn begin_download_run(
        &self,
        id: &str,
        expected_generation: i64,
    ) -> Result<Option<DownloadRow>> {
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation != expected_generation {
            return Ok(None);
        }
        if row.state != DownloadState::Queued || expected_generation == i64::MAX {
            return Err(StoreError::Invalid(
                "new run requires a queued row and valid generation".into(),
            ));
        }
        let updated = self.conn.execute(
            "UPDATE downloads SET state = 'probing', run_id = lower(hex(randomblob(16))), pending_stop = 'none', pause_reason = 'none', generation = generation + 1, updated_at = ?1 WHERE id = ?2 AND generation = ?3 AND state = 'queued'",
            params![now_ms(), id, expected_generation],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_download(id)
    }

    /// Compare the generation and persist a stop request for an active run.
    /// Scheduler requests cannot override an explicit user request. Returns
    /// None when the caller's generation is stale; no engine is signaled here.
    pub fn compare_and_set_pending_stop(
        &self,
        id: &str,
        expected_generation: i64,
        request: PendingStop,
    ) -> Result<Option<DownloadRow>> {
        if request == PendingStop::None || expected_generation == i64::MAX {
            return Err(StoreError::Invalid("invalid pending stop request".into()));
        }
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation != expected_generation {
            return Ok(None);
        }
        if !matches!(
            row.state,
            DownloadState::Probing | DownloadState::Downloading
        ) {
            return Err(StoreError::Invalid(
                "stop intent requires an active download".into(),
            ));
        }
        // Precedence UserCancel > UserPause > SchedulerPause: a stop
        // request may only be upgraded, never downgraded (C46).
        fn precedence(stop: PendingStop) -> u8 {
            match stop {
                PendingStop::None => 0,
                PendingStop::SchedulerPause => 1,
                PendingStop::UserPause => 2,
                PendingStop::UserCancel => 3,
            }
        }
        if precedence(request) <= precedence(row.pending_stop) {
            return Ok(Some(row));
        }
        let effective = request;
        let updated = self.conn.execute(
            "UPDATE downloads SET pending_stop = ?1, generation = generation + 1, updated_at = ?2 WHERE id = ?3 AND generation = ?4",
            params![effective.as_str(), now_ms(), id, expected_generation],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_download(id)
    }

    /// Recover an interrupted active row in one atomic write. Call only when
    /// the prior process and its engine are known to have exited. Auto-resume
    /// applies solely when no explicit or scheduler stop was pending. Returns
    /// `None` for a stale generation; non-active rows are rejected. If a
    /// destination or run-specific proof exists, completion is ambiguous:
    /// fail closed even if an explicit stop was pending. Publication may have
    /// won the race, so treating it as a confirmed pause/cancel is unsafe.
    pub fn recover_interrupted_download(
        &self,
        id: &str,
        expected_generation: i64,
        auto_resume: bool,
        publication_ambiguous: bool,
    ) -> Result<Option<DownloadRow>> {
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation != expected_generation {
            return Ok(None);
        }
        if expected_generation == i64::MAX
            || !matches!(
                row.state,
                DownloadState::Probing
                    | DownloadState::Downloading
                    | DownloadState::Merging
                    | DownloadState::Verifying
            )
        {
            return Err(StoreError::Invalid(
                "recovery requires an interrupted active download and valid generation".into(),
            ));
        }
        let (target, reason) = match row.pending_stop {
            _ if publication_ambiguous => (DownloadState::Failed, PauseReason::None),
            PendingStop::UserCancel => (DownloadState::Cancelled, PauseReason::None),
            PendingStop::UserPause => (DownloadState::Paused, PauseReason::User),
            PendingStop::SchedulerPause => (DownloadState::Paused, PauseReason::Scheduler),
            PendingStop::None if auto_resume => (DownloadState::Queued, PauseReason::None),
            PendingStop::None => (DownloadState::Paused, PauseReason::User),
        };
        let error_json = if target == DownloadState::Failed {
            Some(serde_json::to_string(&DmError::retryable("completion_unconfirmed", "Publication may have started, but the download could not be confirmed complete", "Inspect the destination, partial and proof files before retrying"))
                .map_err(|e| StoreError::Invalid(e.to_string()))?)
        } else {
            None
        };
        // Called only after an engine has stopped or during restart. The
        // Downloading -> Queued case is forbidden while an engine is live.
        let updated = self.conn.execute(
            "UPDATE downloads SET state = ?1, pause_reason = ?2, pending_stop = 'none', auto_start = CASE WHEN ?1 = 'queued' THEN 1 ELSE auto_start END, generation = generation + 1, updated_at = ?3, error_json = ?6 WHERE id = ?4 AND generation = ?5 AND state IN ('probing', 'downloading', 'merging', 'verifying')",
            params![target.as_str(), reason.as_str(), now_ms(), id, expected_generation, error_json],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_download(id)
    }

    /// Atomically commit an already published file and its history. Call only
    /// after a successful live engine result for this run, or during restart
    /// after verifying durable, run-specific publication evidence and ensuring
    /// the prior engine has exited. Filename/size alone are not proof. Pending
    /// stop requests lose to verified completion. On failure the transaction
    /// rolls back; callers must not automatically restart the published file.
    /// Returns `None` for stale generations or run IDs and rejects non-active rows.
    pub fn commit_published_completion(
        &self,
        id: &str,
        expected_generation: i64,
        expected_run_id: &str,
        size: i64,
    ) -> Result<Option<DownloadRow>> {
        if size < 0 || expected_generation == i64::MAX || expected_run_id.is_empty() {
            return Err(StoreError::Invalid(
                "invalid completion size or generation".into(),
            ));
        }
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let row = self
            .get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if row.generation != expected_generation || row.run_id.as_deref() != Some(expected_run_id) {
            return Ok(None);
        }
        if !matches!(
            row.state,
            DownloadState::Probing | DownloadState::Downloading
        ) {
            return Err(StoreError::Invalid(
                "completion recovery requires an interrupted active download".into(),
            ));
        }
        let filename = row.filename.as_ref().ok_or_else(|| {
            StoreError::Invalid("completion recovery requires a persisted filename".into())
        })?;
        let changed = tx.execute(
            "UPDATE downloads SET state = 'completed', pause_reason = 'none', pending_stop = 'none', downloaded = ?1, size = ?1, error_json = NULL, generation = generation + 1, updated_at = ?2 WHERE id = ?3 AND generation = ?4 AND state IN ('probing', 'downloading') AND run_id = ?5",
            params![size, now_ms(), id, expected_generation, expected_run_id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        // Private-mode downloads never enter history (file is kept).
        if !row.private {
            tx.execute("INSERT INTO history(url, filename, download_id, size, completed_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![row.url, filename, id, size, now_ms()])?;
        }
        tx.commit()?;
        self.get_download(id)
    }

    /// Persists transfer progress. `size` replaces the stored total when
    /// known (pass `None` to keep the current value).
    pub fn update_progress(&self, id: &str, downloaded: i64, size: Option<i64>) -> Result<()> {
        if downloaded < 0 || size.is_some_and(|s| s < 0) {
            return Err(invalid("downloaded and size must be >= 0"));
        }
        if size.is_some_and(|s| downloaded > s) {
            return Err(invalid("downloaded must not exceed size"));
        }
        // A stale progress writer must not regress a completed row (C38).
        let changed = match size {
            Some(s) => self.conn.execute(
                "UPDATE downloads SET downloaded = ?1, size = ?2, updated_at = ?3 WHERE id = ?4 AND state != 'completed'",
                params![downloaded, s, now_ms(), id],
            )?,
            None => self.conn.execute(
                "UPDATE downloads SET downloaded = ?1, updated_at = ?2 WHERE id = ?3 AND state != 'completed'",
                params![downloaded, now_ms(), id],
            )?,
        };
        if changed == 0 {
            return match self.get_download(id)? {
                None => Err(StoreError::NotFound(id.to_owned())),
                Some(_) => Err(invalid("cannot update progress of a completed download")),
            };
        }
        Ok(())
    }

    /// Records (or clears) the typed error of a download.
    pub fn set_error(&self, id: &str, error: Option<&DmError>) -> Result<()> {
        let json = match error {
            Some(e) => {
                Some(serde_json::to_string(e).map_err(|e| StoreError::Invalid(e.to_string()))?)
            }
            None => None,
        };
        let changed = self.conn.execute(
            "UPDATE downloads SET error_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![json, now_ms(), id],
        )?;
        ensure_changed(changed, id)
    }

    /// Updates probe metadata learned before/during start.
    #[allow(clippy::too_many_arguments)]
    pub fn set_meta(
        &self,
        id: &str,
        final_url: Option<&str>,
        filename: Option<&str>,
        size: Option<i64>,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<()> {
        if size.is_some_and(|s| s < 0) {
            return Err(invalid("size must be >= 0"));
        }
        let changed = self.conn.execute(
            "UPDATE downloads SET final_url = COALESCE(?1, final_url), \
             filename = COALESCE(?2, filename), size = COALESCE(?3, size), \
             etag = COALESCE(?4, etag), last_modified = COALESCE(?5, last_modified), \
             updated_at = ?6 WHERE id = ?7",
            params![final_url, filename, size, etag, last_modified, now_ms(), id],
        )?;
        ensure_changed(changed, id)
    }

    /// Sets the checksum computed on completion.
    pub fn set_checksum_actual(&self, id: &str, checksum: Option<&str>) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE downloads SET checksum_actual = ?1, updated_at = ?2 WHERE id = ?3",
            params![checksum, now_ms(), id],
        )?;
        ensure_changed(changed, id)
    }

    /// Sets (or clears, with `None`) the expected checksum.
    pub fn set_checksum_expected(&self, id: &str, checksum: Option<&str>) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE downloads SET checksum_expected = ?1, updated_at = ?2 WHERE id = ?3",
            params![checksum, now_ms(), id],
        )?;
        ensure_changed(changed, id)
    }

    /// Refresh-address: point a stopped/queued download at a new URL
    /// (e.g. a fresh signed link). Clears final_url/etag/last_modified/
    /// error; downloaded bytes and segment rows are kept so the engine
    /// can resume. Only queued/paused/failed/cancelled rows may move —
    /// an active or completed row is rejected, never yanked mid-run.
    pub fn update_url(&self, id: &str, url: &str) -> Result<DownloadRow> {
        if url.trim().is_empty() {
            return Err(invalid("url must not be empty"));
        }
        let changed = self.conn.execute(
            "UPDATE downloads SET url = ?1, final_url = NULL, etag = NULL, \
             last_modified = NULL, error_json = NULL, generation = generation + 1, \
             updated_at = ?2 WHERE id = ?3 \
             AND state IN ('queued', 'paused', 'failed', 'cancelled')",
            params![url, now_ms(), id],
        )?;
        if changed == 0 {
            return match self.get_download(id)? {
                None => Err(StoreError::NotFound(id.to_owned())),
                Some(row) => Err(StoreError::InvalidTransition {
                    from: row.state.as_str().to_owned(),
                    to: "refresh_address".to_owned(),
                }),
            };
        }
        self.get_download(id)?
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))
    }

    /// Sets scheduling priority (higher runs earlier).
    pub fn set_priority(&self, id: &str, priority: i64) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE downloads SET priority = ?1, updated_at = ?2 WHERE id = ?3",
            params![priority, now_ms(), id],
        )?;
        ensure_changed(changed, id)
    }

    /// Sets the manual position within a queue.
    pub fn set_position(&self, id: &str, position: i64) -> Result<()> {
        if position < 0 {
            return Err(invalid("position must be >= 0"));
        }
        let changed = self.conn.execute(
            "UPDATE downloads SET position = ?1, updated_at = ?2 WHERE id = ?3",
            params![position, now_ms(), id],
        )?;
        ensure_changed(changed, id)
    }

    /// Moves a download to another queue (tail position unless given).
    pub fn move_to_queue(&self, id: &str, queue_id: &str, position: Option<i64>) -> Result<()> {
        if position.is_some_and(|p| p < 0) {
            return Err(invalid("position must be >= 0"));
        }
        let tx = if self.conn.is_autocommit() {
            Some(rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )?)
        } else {
            None
        };
        if self.get_queue(queue_id)?.is_none() {
            return Err(StoreError::NotFound(format!("queue: {queue_id}")));
        }
        let pos = match position {
            Some(p) => p,
            None => self.next_position(queue_id)?,
        };
        let changed = self.conn.execute(
            "UPDATE downloads SET queue_id = ?1, position = ?2, updated_at = ?3 WHERE id = ?4",
            params![queue_id, pos, now_ms(), id],
        )?;
        ensure_changed(changed, id)?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(())
    }

    /// Sets (or clears, with `None`) the category of a download —
    /// IDM-style drag-to-category. Unknown ids fail the FK check.
    pub fn set_download_category(&self, id: &str, category_id: Option<&str>) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE downloads SET category_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![category_id, now_ms(), id],
        )?;
        ensure_changed(changed, id)
    }

    /// Sets connections / speed limit for a download.
    pub fn set_transfer_options(
        &self,
        id: &str,
        connections: Option<i64>,
        speed_limit_bps: Option<i64>,
    ) -> Result<()> {
        validate_connections(connections)?;
        validate_speed(speed_limit_bps)?;
        let changed = self.conn.execute(
            "UPDATE downloads SET connections = COALESCE(?1, connections), \
             speed_limit_bps = COALESCE(?2, speed_limit_bps), updated_at = ?3 WHERE id = ?4",
            params![connections, speed_limit_bps, now_ms(), id],
        )?;
        ensure_changed(changed, id)
    }

    /// Deletes a download and its segments (FK cascade) and history rows.
    pub fn delete_download(&self, id: &str) -> Result<()> {
        // History + download delete atomically (C40).
        let tx = if self.conn.is_autocommit() {
            Some(rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )?)
        } else {
            None
        };
        self.conn
            .execute("DELETE FROM history WHERE download_id = ?1", params![id])?;
        let n = self
            .conn
            .execute("DELETE FROM downloads WHERE id = ?1", params![id])?;
        if n == 0 {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(())
    }

    // ---- segments -----------------------------------------------------

    /// Replaces all segment rows of a download (manager mirrors the
    /// engine sidecar here about once per second).
    pub fn replace_segments(&self, download_id: &str, segments: &[SegmentRow]) -> Result<()> {
        // Validate the mirror before it can feed the UI (C48).
        if segments.len() > 100_000 {
            return Err(invalid("too many segments"));
        }
        let mut idx_seen = std::collections::HashSet::new();
        let mut ranges: Vec<(i64, i64)> = Vec::with_capacity(segments.len());
        for seg in segments {
            if seg.idx < 0 || !idx_seen.insert(seg.idx) {
                return Err(invalid("segment idx must be unique and >= 0"));
            }
            if seg.start < 0 || seg.end <= seg.start {
                return Err(invalid("segment range must satisfy 0 <= start < end"));
            }
            if seg.downloaded < 0 || seg.downloaded > seg.end - seg.start {
                return Err(invalid("segment downloaded out of range"));
            }
            ranges.push((seg.start, seg.end));
        }
        ranges.sort_unstable();
        if ranges.windows(2).any(|w| w[1].0 < w[0].1) {
            return Err(invalid("segments must not overlap"));
        }
        if self.get_download(download_id)?.is_none() {
            return Err(StoreError::NotFound(download_id.to_owned()));
        }
        // Skip the rewrite when nothing changed (manager mirrors ~1/s).
        let existing = self.list_segments(download_id)?;
        let mut incoming: Vec<SegmentRow> = segments.to_vec();
        incoming.sort_by_key(|seg| seg.idx);
        let unchanged = existing.len() == incoming.len()
            && existing.iter().zip(&incoming).all(|(a, b)| {
                a.idx == b.idx
                    && a.start == b.start
                    && a.end == b.end
                    && a.downloaded == b.downloaded
            });
        if unchanged {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM segments WHERE download_id = ?1",
            params![download_id],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO segments(download_id, idx, start, end, downloaded) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for seg in segments {
                stmt.execute(params![
                    download_id,
                    seg.idx,
                    seg.start,
                    seg.end,
                    seg.downloaded
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists segment rows of a download ordered by index.
    pub fn list_segments(&self, download_id: &str) -> Result<Vec<SegmentRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT download_id, idx, start, end, downloaded FROM segments \
             WHERE download_id = ?1 ORDER BY idx ASC",
        )?;
        let rows = stmt.query_map(params![download_id], |r| {
            Ok(SegmentRow {
                download_id: r.get(0)?,
                idx: r.get(1)?,
                start: r.get(2)?,
                end: r.get(3)?,
                downloaded: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // ---- queues -------------------------------------------------------

    /// Creates a queue.
    pub fn create_queue(&self, name: &str, parallel_limit: i64) -> Result<QueueRow> {
        let name = validate_name(name, "queue")?;
        if parallel_limit < 0 {
            return Err(invalid("parallel_limit must be >= 0"));
        }
        if self
            .list_queues()?
            .iter()
            .any(|q| q.name.eq_ignore_ascii_case(&name))
        {
            return Err(invalid("queue name already exists"));
        }
        let id = new_id("queue");
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO queues(id, name, parallel_limit, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, name, parallel_limit, now],
        )?;
        Ok(QueueRow {
            id,
            name,
            parallel_limit,
            speed_limit_bps: 0,
            created_at: now,
        })
    }

    /// Lists queues oldest-first.
    pub fn list_queues(&self) -> Result<Vec<QueueRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, parallel_limit, created_at, speed_limit_bps FROM queues ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(QueueRow {
                id: r.get(0)?,
                name: r.get(1)?,
                parallel_limit: r.get(2)?,
                created_at: r.get(3)?,
                speed_limit_bps: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Fetches one queue.
    pub fn get_queue(&self, id: &str) -> Result<Option<QueueRow>> {
        self.conn
            .query_row(
                "SELECT id, name, parallel_limit, created_at, speed_limit_bps FROM queues WHERE id = ?1",
                params![id],
                |r| {
                    Ok(QueueRow {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        parallel_limit: r.get(2)?,
                        created_at: r.get(3)?,
                        speed_limit_bps: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Sets a queue's parallel limit (0 = global limit only).
    pub fn set_queue_parallel(&self, id: &str, parallel_limit: i64) -> Result<()> {
        if parallel_limit < 0 {
            return Err(invalid("parallel_limit must be >= 0"));
        }
        let n = self.conn.execute(
            "UPDATE queues SET parallel_limit = ?1 WHERE id = ?2",
            params![parallel_limit, id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        Ok(())
    }

    /// Sets a shared queue rate in bytes/sec, with zero meaning unlimited.
    pub fn set_queue_speed_limit(&self, id: &str, limit: i64) -> Result<()> {
        if !(0..=1_000_000_000_000).contains(&limit) {
            return Err(StoreError::Invalid(
                "queue speed limit must be in 0..=1000000000000".into(),
            ));
        }
        let n = self.conn.execute(
            "UPDATE queues SET speed_limit_bps = ?1 WHERE id = ?2",
            params![limit, id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        Ok(())
    }

    /// Deletes a queue, moving its downloads to the default queue.
    /// The last remaining queue cannot be deleted.
    pub fn delete_queue(&self, id: &str) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let queues = self.list_queues()?;
        if !queues.iter().any(|q| q.id == id) {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        if queues.len() <= 1 {
            return Err(StoreError::Invalid("cannot delete the last queue".into()));
        }
        let default_id = if id == queues[0].id {
            queues[1].id.clone()
        } else {
            queues[0].id.clone()
        };
        // Renumber moved downloads after the target queue's tail so
        // positions cannot collide (C40), bumping their generation.
        let mut stmt = tx.prepare(
            "SELECT id FROM downloads WHERE queue_id = ?1 \
             ORDER BY priority DESC, position ASC, created_at ASC, id ASC",
        )?;
        let moved: Vec<String> = stmt
            .query_map(params![id], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        drop(stmt);
        let next = self.next_position(&default_id)?;
        for (offset, download_id) in moved.into_iter().enumerate() {
            let next = next + offset as i64;
            tx.execute(
                "UPDATE downloads SET queue_id = ?1, position = ?2, \
                 generation = generation + 1, updated_at = ?3 WHERE id = ?4",
                params![default_id, next, now_ms(), download_id],
            )?;
        }
        // Rules/sites pointing at the queue are nulled by FK; schedule
        // and bandwidth windows cascade (documented behavior).
        let changed = tx.execute("DELETE FROM queues WHERE id = ?1", params![id])?;
        ensure_changed(changed, id)?;
        tx.commit()?;
        Ok(())
    }

    /// Persists a weekly window. Disabled windows may overlap.
    /// Enabled windows constrain starts in their global or queue scope.
    pub fn create_schedule_window(
        &self,
        queue_id: Option<&str>,
        window: dm_core::schedule::WeeklyWindow,
        enabled: bool,
    ) -> Result<ScheduleWindowRow> {
        window
            .validate()
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if let Some(id) = queue_id {
            if self.get_queue(id)?.is_none() {
                return Err(StoreError::NotFound(format!("queue: {id}")));
            }
        }
        if enabled {
            self.check_schedule_conflicts(queue_id, window, None)?;
        }
        let row = ScheduleWindowRow {
            id: new_id("schedule"),
            queue_id: queue_id.map(str::to_owned),
            window,
            enabled,
            created_at: now_ms(),
        };
        tx.execute("INSERT INTO schedule_windows(id, queue_id, start_minute, duration_minutes, enabled, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![row.id, row.queue_id, row.window.start, row.window.duration, row.enabled, row.created_at])?;
        tx.commit()?;
        Ok(row)
    }

    // Caller holds an immediate transaction so validation and writes are atomic.
    fn check_schedule_conflicts(
        &self,
        queue_id: Option<&str>,
        window: dm_core::schedule::WeeklyWindow,
        except: Option<&str>,
    ) -> Result<()> {
        for row in self.list_schedule_windows()? {
            if row.enabled
                && row.queue_id.as_deref() == queue_id
                && Some(row.id.as_str()) != except
                && window
                    .overlaps(&row.window)
                    .map_err(|e| StoreError::Invalid(e.to_string()))?
            {
                return Err(StoreError::Invalid(format!(
                    "schedule overlaps enabled window {} in the same scope",
                    row.id
                )));
            }
        }
        Ok(())
    }

    /// Lists windows in creation order.
    pub fn list_schedule_windows(&self) -> Result<Vec<ScheduleWindowRow>> {
        let mut stmt = self.conn.prepare("SELECT id, queue_id, start_minute, duration_minutes, enabled, created_at FROM schedule_windows ORDER BY created_at, rowid")?;
        let rows = stmt.query_map([], |r| {
            Ok(ScheduleWindowRow {
                id: r.get(0)?,
                queue_id: r.get(1)?,
                window: dm_core::schedule::WeeklyWindow {
                    start: r.get(2)?,
                    duration: r.get(3)?,
                },
                enabled: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Enables or disables a window, rejecting conflicts on enable.
    pub fn set_schedule_window_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let row = self
            .list_schedule_windows()?
            .into_iter()
            .find(|row| row.id == id)
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if enabled {
            self.check_schedule_conflicts(row.queue_id.as_deref(), row.window, Some(id))?;
        }
        tx.execute(
            "UPDATE schedule_windows SET enabled = ?1 WHERE id = ?2",
            params![enabled, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Removes a window.
    pub fn delete_schedule_window(&self, id: &str) -> Result<()> {
        let n = self
            .conn
            .execute("DELETE FROM schedule_windows WHERE id = ?1", params![id])?;
        if n == 0 {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        Ok(())
    }

    // ---- bandwidth profiles and windows -------------------------------

    /// Creates a named bandwidth profile.
    pub fn create_bandwidth_profile(&self, name: &str, rate: i64) -> Result<BandwidthProfile> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 100 {
            return Err(StoreError::Invalid(
                "profile name must contain 1..=100 characters".into(),
            ));
        }
        if !(0..=1_000_000_000_000).contains(&rate) {
            return Err(StoreError::Invalid(
                "profile rate must be in 0..=1000000000000".into(),
            ));
        }
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if self
            .list_bandwidth_profiles()?
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(name))
        {
            return Err(StoreError::Invalid("profile name already exists".into()));
        }
        let row = BandwidthProfile {
            id: new_id("profile"),
            name: name.to_owned(),
            speed_limit_bps: rate,
            created_at: now_ms(),
        };
        tx.execute("INSERT INTO bandwidth_profiles(id,name,speed_limit_bps,created_at) VALUES (?1,?2,?3,?4)", params![row.id, row.name, row.speed_limit_bps, row.created_at])?;
        tx.commit()?;
        Ok(row)
    }

    /// Lists profiles in creation order.
    pub fn list_bandwidth_profiles(&self) -> Result<Vec<BandwidthProfile>> {
        let mut stmt = self.conn.prepare("SELECT id,name,speed_limit_bps,created_at FROM bandwidth_profiles ORDER BY created_at,rowid")?;
        let rows = stmt.query_map([], |r| {
            Ok(BandwidthProfile {
                id: r.get(0)?,
                name: r.get(1)?,
                speed_limit_bps: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Renames / re-rates a profile, including one in use by windows
    /// (C47), so changing a rate does not require delete-and-recreate.
    pub fn update_bandwidth_profile(
        &self,
        id: &str,
        name: &str,
        rate: i64,
    ) -> Result<BandwidthProfile> {
        let name = validate_name(name, "profile")?;
        if name.chars().count() > 100 {
            return Err(invalid("profile name must contain 1..=100 characters"));
        }
        if !(0..=1_000_000_000_000).contains(&rate) {
            return Err(invalid("profile rate must be in 0..=1000000000000"));
        }
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let profiles = self.list_bandwidth_profiles()?;
        let current = profiles
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        if profiles
            .iter()
            .any(|p| p.id != id && p.name.eq_ignore_ascii_case(&name))
        {
            return Err(invalid("profile name already exists"));
        }
        let created_at = current.created_at;
        tx.execute(
            "UPDATE bandwidth_profiles SET name = ?1, speed_limit_bps = ?2 WHERE id = ?3",
            params![name, rate, id],
        )?;
        tx.commit()?;
        Ok(BandwidthProfile {
            id: id.to_owned(),
            name,
            speed_limit_bps: rate,
            created_at,
        })
    }

    /// Deletes an unused profile. Windows referencing it must be removed first.
    pub fn delete_bandwidth_profile(&self, id: &str) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let refs: i64 = tx.query_row(
            "SELECT count(*) FROM bandwidth_windows WHERE profile_id=?1",
            params![id],
            |r| r.get(0),
        )?;
        if refs > 0 {
            return Err(StoreError::Invalid(
                "profile is used by a bandwidth window; delete that window first".into(),
            ));
        }
        if tx.execute("DELETE FROM bandwidth_profiles WHERE id=?1", params![id])? == 0 {
            return Err(StoreError::NotFound(id.into()));
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists profile windows together with their current profile rate.
    pub fn list_bandwidth_windows(&self) -> Result<Vec<BandwidthWindow>> {
        let mut stmt = self.conn.prepare("SELECT w.id,w.queue_id,w.profile_id,p.name,p.speed_limit_bps,w.start_minute,w.duration_minutes,w.enabled,w.created_at FROM bandwidth_windows w JOIN bandwidth_profiles p ON p.id=w.profile_id ORDER BY w.created_at,w.rowid")?;
        let rows = stmt.query_map([], |r| {
            Ok(BandwidthWindow {
                id: r.get(0)?,
                queue_id: r.get(1)?,
                profile_id: r.get(2)?,
                profile_name: r.get(3)?,
                speed_limit_bps: r.get(4)?,
                window: dm_core::schedule::WeeklyWindow {
                    start: r.get(5)?,
                    duration: r.get(6)?,
                },
                enabled: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    fn check_bandwidth_conflicts(
        &self,
        scope: Option<&str>,
        window: dm_core::schedule::WeeklyWindow,
        except: Option<&str>,
    ) -> Result<()> {
        for row in self.list_bandwidth_windows()? {
            if row.enabled
                && row.queue_id.as_deref() == scope
                && Some(row.id.as_str()) != except
                && window
                    .overlaps(&row.window)
                    .map_err(|e| StoreError::Invalid(e.to_string()))?
            {
                return Err(StoreError::Invalid(format!(
                    "bandwidth window overlaps enabled window {} in the same scope",
                    row.id
                )));
            }
        }
        Ok(())
    }

    /// Creates a weekly profile window. Enabled overlaps in the same scope are rejected.
    pub fn create_bandwidth_window(
        &self,
        queue_id: Option<&str>,
        profile_id: &str,
        window: dm_core::schedule::WeeklyWindow,
        enabled: bool,
    ) -> Result<BandwidthWindow> {
        window
            .validate()
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if let Some(q) = queue_id {
            if self.get_queue(q)?.is_none() {
                return Err(StoreError::NotFound(format!("queue: {q}")));
            }
        }
        let profile = self
            .list_bandwidth_profiles()?
            .into_iter()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| StoreError::NotFound("profile not found".into()))?;
        if enabled {
            self.check_bandwidth_conflicts(queue_id, window, None)?;
        }
        let row = BandwidthWindow {
            id: new_id("bandwidth"),
            queue_id: queue_id.map(str::to_owned),
            profile_id: profile.id,
            profile_name: profile.name,
            speed_limit_bps: profile.speed_limit_bps,
            window,
            enabled,
            created_at: now_ms(),
        };
        tx.execute("INSERT INTO bandwidth_windows(id,queue_id,profile_id,start_minute,duration_minutes,enabled,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)", params![row.id,row.queue_id,row.profile_id,row.window.start,row.window.duration,row.enabled,row.created_at])?;
        tx.commit()?;
        Ok(row)
    }

    /// Enables or disables a bandwidth window.
    pub fn set_bandwidth_window_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let row = self
            .list_bandwidth_windows()?
            .into_iter()
            .find(|w| w.id == id)
            .ok_or_else(|| StoreError::NotFound(id.into()))?;
        if enabled {
            self.check_bandwidth_conflicts(row.queue_id.as_deref(), row.window, Some(id))?;
        }
        tx.execute(
            "UPDATE bandwidth_windows SET enabled=?1 WHERE id=?2",
            params![enabled, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Deletes a profile window.
    pub fn delete_bandwidth_window(&self, id: &str) -> Result<()> {
        if self
            .conn
            .execute("DELETE FROM bandwidth_windows WHERE id=?1", params![id])?
            == 0
        {
            return Err(StoreError::NotFound(id.into()));
        }
        Ok(())
    }

    // ---- categories ---------------------------------------------------

    /// Creates a category.
    pub fn create_category(&self, name: &str, save_path: Option<&str>) -> Result<CategoryRow> {
        let name = validate_name(name, "category")?;
        if self
            .list_categories()?
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case(&name))
        {
            return Err(invalid("category name already exists"));
        }
        let id = new_id("cat");
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO categories(id, name, save_path, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, name, save_path, now],
        )?;
        Ok(CategoryRow {
            id,
            name,
            save_path: save_path.map(str::to_owned),
            created_at: now,
        })
    }

    /// Lists categories oldest-first.
    pub fn list_categories(&self) -> Result<Vec<CategoryRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, save_path, created_at FROM categories ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(CategoryRow {
                id: r.get(0)?,
                name: r.get(1)?,
                save_path: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Updates a category's name and/or save path.
    /// `save_path`: `None` = keep current, `Some(None)` = clear (fall
    /// back to the default `<folder>/<name>` subfolder), `Some(Some(p))`
    /// = set a folder. Empty names keep the previous name.
    pub fn update_category(
        &self,
        id: &str,
        name: Option<&str>,
        save_path: Option<Option<&str>>,
    ) -> Result<CategoryRow> {
        let current = self
            .list_categories()?
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| StoreError::NotFound(id.into()))?;
        let requested = name.map(str::trim).unwrap_or("").to_owned();
        let new_name = if requested.is_empty() {
            current.name.clone()
        } else {
            requested
        };
        // Preserve meaningful leading/trailing spaces in paths; only a
        // blank path clears the folder (C45).
        let new_path = match save_path {
            None => current.save_path.clone(),
            Some(p) => p.filter(|s| !s.trim().is_empty()).map(str::to_owned),
        };
        let n = self.conn.execute(
            "UPDATE categories SET name = ?1, save_path = ?2 WHERE id = ?3",
            params![new_name, new_path, id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(id.into()));
        }
        Ok(CategoryRow {
            id: id.to_owned(),
            name: new_name,
            save_path: new_path,
            created_at: current.created_at,
        })
    }

    /// Deletes a category (downloads' category_id is nulled by FK).
    pub fn delete_category(&self, id: &str) -> Result<()> {
        let n = self
            .conn
            .execute("DELETE FROM categories WHERE id = ?1", params![id])?;
        if n == 0 {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        Ok(())
    }

    // ---- rules --------------------------------------------------------

    /// Creates a rule.
    #[allow(clippy::too_many_arguments)]
    pub fn create_rule(
        &self,
        name: &str,
        pattern_type: PatternType,
        pattern: &str,
        category_id: Option<&str>,
        queue_id: Option<&str>,
        connections: Option<i64>,
        speed_limit_bps: Option<i64>,
        enabled: bool,
    ) -> Result<RuleRow> {
        let name = validate_name(name, "rule")?;
        if pattern.trim().is_empty() {
            return Err(invalid("rule pattern must not be empty"));
        }
        validate_connections(connections)?;
        validate_speed(speed_limit_bps)?;
        let tx = if self.conn.is_autocommit() {
            Some(rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )?)
        } else {
            None
        };
        let id = new_id("rule");
        let now = now_ms();
        let position: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM rules",
            [],
            |r| r.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO rules(id, name, pattern_type, pattern, category_id, queue_id, \
             connections, speed_limit_bps, enabled, position, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id,
                name,
                pattern_type.as_str(),
                pattern,
                category_id,
                queue_id,
                connections,
                speed_limit_bps,
                enabled as i64,
                position,
                now,
            ],
        )?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(RuleRow {
            id,
            name,
            pattern_type: pattern_type.as_str().to_owned(),
            pattern: pattern.to_owned(),
            category_id: category_id.map(str::to_owned),
            queue_id: queue_id.map(str::to_owned),
            connections,
            speed_limit_bps,
            enabled,
            position,
            created_at: now,
        })
    }

    /// Lists rules in match order (position ASC, created_at ASC).
    pub fn list_rules(&self) -> Result<Vec<RuleRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, pattern_type, pattern, category_id, queue_id, connections, \
             speed_limit_bps, enabled, position, created_at FROM rules \
             ORDER BY position ASC, created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], map_rule)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Deletes a rule.
    pub fn delete_rule(&self, id: &str) -> Result<()> {
        let n = self
            .conn
            .execute("DELETE FROM rules WHERE id = ?1", params![id])?;
        if n == 0 {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        Ok(())
    }

    /// Enables or disables a rule.
    pub fn set_rule_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE rules SET enabled = ?1 WHERE id = ?2",
            params![enabled as i64, id],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(id.to_owned()));
        }
        Ok(())
    }

    /// First enabled rule (match order) whose pattern matches `url`.
    pub fn match_rule(&self, url: &str) -> Result<Option<RuleRow>> {
        for rule in self.list_rules()? {
            if !rule.enabled {
                continue;
            }
            if let Some(kind) = PatternType::parse(&rule.pattern_type) {
                if rule_matches(kind, &rule.pattern, url) {
                    return Ok(Some(rule));
                }
            }
        }
        Ok(None)
    }

    // ---- sites --------------------------------------------------------

    /// Inserts or updates the Site Manager entry for an exact host.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_site(
        &self,
        host: &str,
        category_id: Option<&str>,
        queue_id: Option<&str>,
        referer: Option<&str>,
        user_agent: Option<&str>,
        proxy_id: Option<&str>,
        connections: Option<i64>,
        speed_limit_bps: Option<i64>,
    ) -> Result<SiteRow> {
        let host = normalize_site_host(host);
        if host.is_empty() {
            return Err(invalid("site host must not be empty"));
        }
        validate_connections(connections)?;
        validate_speed(speed_limit_bps)?;
        if let Some(proxy_id) = proxy_id {
            let exists: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM proxies WHERE id = ?1)",
                params![proxy_id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(StoreError::NotFound(format!("proxy: {proxy_id}")));
            }
        }
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO sites(id, host, category_id, queue_id, referer, user_agent, proxy_id, \
             connections, speed_limit_bps, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10) \
             ON CONFLICT(host) DO UPDATE SET category_id = excluded.category_id, \
             queue_id = excluded.queue_id, referer = excluded.referer, \
             user_agent = excluded.user_agent, proxy_id = excluded.proxy_id, \
             connections = excluded.connections, speed_limit_bps = excluded.speed_limit_bps, \
             updated_at = excluded.updated_at",
            params![
                new_id("site"),
                host,
                category_id,
                queue_id,
                referer,
                user_agent,
                proxy_id,
                connections,
                speed_limit_bps,
                now,
            ],
        )?;
        self.get_site(&host)?
            .ok_or_else(|| StoreError::NotFound(host.clone()))
    }

    /// Fetches the site entry for an exact host.
    pub fn get_site(&self, host: &str) -> Result<Option<SiteRow>> {
        self.conn
            .query_row(
                "SELECT id, host, category_id, queue_id, referer, user_agent, proxy_id, \
                 connections, speed_limit_bps, created_at, updated_at FROM sites WHERE host = ?1",
                params![normalize_site_host(host)],
                map_site,
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Lists site entries by host.
    pub fn list_sites(&self) -> Result<Vec<SiteRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, host, category_id, queue_id, referer, user_agent, proxy_id, \
             connections, speed_limit_bps, created_at, updated_at FROM sites ORDER BY host ASC",
        )?;
        let rows = stmt.query_map([], map_site)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Deletes a site entry by host.
    pub fn delete_site(&self, host: &str) -> Result<()> {
        let n = self.conn.execute(
            "DELETE FROM sites WHERE host = ?1",
            params![normalize_site_host(host)],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(host.to_owned()));
        }
        Ok(())
    }

    // ---- proxies ------------------------------------------------------

    /// Creates a proxy entry (password stored only as a keychain ref).
    #[allow(clippy::too_many_arguments)]
    pub fn create_proxy(
        &self,
        name: &str,
        scheme: &str,
        host: &str,
        port: i64,
        username: Option<&str>,
        password_ref: Option<&str>,
        enabled: bool,
    ) -> Result<ProxyRow> {
        let name = validate_name(name, "proxy")?;
        let scheme = scheme.trim().to_ascii_lowercase();
        if scheme != "http" && scheme != "socks5" {
            return Err(invalid("proxy scheme must be http or socks5"));
        }
        let host = host.trim();
        if host.is_empty() {
            return Err(invalid("proxy host must not be empty"));
        }
        if !(1..=65535).contains(&port) {
            return Err(invalid("proxy port must be 1..=65535"));
        }
        let id = new_id("proxy");
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO proxies(id, name, scheme, host, port, username, password_ref, enabled, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, name, scheme, host, port, username, password_ref, enabled as i64, now],
        )?;
        Ok(ProxyRow {
            id,
            name,
            scheme,
            host: host.to_owned(),
            port,
            username: username.map(str::to_owned),
            password_ref: password_ref.map(str::to_owned),
            enabled,
            created_at: now,
        })
    }

    /// Lists proxies oldest-first.
    pub fn list_proxies(&self) -> Result<Vec<ProxyRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, scheme, host, port, username, password_ref, enabled, created_at \
             FROM proxies ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ProxyRow {
                id: r.get(0)?,
                name: r.get(1)?,
                scheme: r.get(2)?,
                host: r.get(3)?,
                port: r.get(4)?,
                username: r.get(5)?,
                password_ref: r.get(6)?,
                enabled: r.get::<_, i64>(7)? != 0,
                created_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Deletes a proxy.
    pub fn delete_proxy(&self, id: &str) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        // No dangling site references (C45); migration-11 trigger also
        // enforces this for direct SQL deletes.
        tx.execute(
            "UPDATE sites SET proxy_id = NULL WHERE proxy_id = ?1",
            params![id],
        )?;
        let n = tx.execute("DELETE FROM proxies WHERE id = ?1", params![id])?;
        ensure_changed(n, id)?;
        tx.commit()?;
        Ok(())
    }

    // ---- settings -----------------------------------------------------

    /// Reads a raw setting value.
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let v: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v)
    }

    /// Writes a raw setting value.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        // Validate known keys at write time (C44); unknown keys are
        // stored verbatim for forward compatibility.
        let parse_i64 = |v: &str| {
            v.trim()
                .parse::<i64>()
                .map_err(|_| invalid(format!("setting {key} must be an integer")))
        };
        match key {
            "auto_resume"
            | "remote_enabled"
            | "torrent_dht_enabled"
            | "auto_extract"
            | "ui_private_mode"
            | "categories_seeded" => {
                if !matches!(value.trim(), "0" | "1" | "true" | "false") {
                    return Err(invalid(format!("setting {key} must be 0 or 1")));
                }
            }
            "max_parallel"
            | "global_speed_limit_bps"
            | "media_speed_limit_bps"
            | "history_retention_days" => {
                if parse_i64(value)? < 0 {
                    return Err(invalid(format!("setting {key} must be >= 0")));
                }
            }
            "default_connections" => {
                if !(1..=32).contains(&parse_i64(value)?) {
                    return Err(invalid("setting default_connections must be 1..=32"));
                }
            }
            "torrent_listen_port" if !(0..=65535).contains(&parse_i64(value)?) => {
                return Err(invalid("setting torrent_listen_port must be 0..=65535"));
            }
            _ => {}
        }
        self.conn.execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Auto-resume interrupted downloads on startup (default: true).
    /// A corrupt stored value (or an unreadable settings row) must not
    /// brick startup: fail safe to *not* auto-starting work, leaving
    /// recovered rows paused for the user to resume explicitly.
    pub fn auto_resume(&self) -> Result<bool> {
        match self.get_setting("auto_resume") {
            Ok(None) => Ok(true),
            Ok(Some(v)) => Ok(matches!(v.trim(), "1" | "true")),
            Err(_) => Ok(false),
        }
    }

    /// Global parallel-download limit (default 4; 0 = unlimited).
    /// Corrupt/negative stored values are errors, never silently
    /// defaulted or treated as unlimited (C44).
    pub fn max_parallel(&self) -> Result<i64> {
        match self.get_setting("max_parallel")? {
            Some(v) => {
                let parsed: i64 = v
                    .trim()
                    .parse()
                    .map_err(|_| invalid("stored max_parallel is invalid"))?;
                if parsed < 0 {
                    return Err(invalid("stored max_parallel is invalid"));
                }
                Ok(parsed)
            }
            None => Ok(4),
        }
    }

    /// Default connections per download (default 4).
    pub fn default_connections(&self) -> Result<i64> {
        match self.get_setting("default_connections")? {
            Some(v) => {
                let parsed: i64 = v
                    .trim()
                    .parse()
                    .map_err(|_| invalid("stored default_connections is invalid"))?;
                if !(1..=32).contains(&parsed) {
                    return Err(invalid("stored default_connections is invalid"));
                }
                Ok(parsed)
            }
            None => Ok(4),
        }
    }

    /// Default save path (default ".").
    pub fn default_save_path(&self) -> Result<String> {
        Ok(self
            .get_setting("default_save_path")?
            .unwrap_or_else(|| ".".to_owned()))
    }

    // ---- history (FTS5) ------------------------------------------------

    /// Records a completed download in history.
    pub fn record_history(
        &self,
        download_id: &str,
        url: &str,
        filename: &str,
        size: Option<i64>,
    ) -> Result<()> {
        if url.trim().is_empty() || filename.trim().is_empty() {
            return Err(invalid("history url and filename must not be empty"));
        }
        if size.is_some_and(|s| s < 0) {
            return Err(invalid("history size must be >= 0"));
        }
        // Private-mode downloads never enter history.
        if self
            .get_download(download_id)?
            .is_some_and(|row| row.private)
        {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO history(url, filename, download_id, size, completed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![url, filename, download_id, size, now_ms()],
        )?;
        Ok(())
    }

    /// Full-text searches history. Terms are ANDed; an empty query
    /// returns the most recent entries. Results newest-first.
    pub fn search_history(&self, query: &str, limit: i64) -> Result<Vec<HistoryRow>> {
        let limit = if limit <= 0 { 50 } else { limit.min(1000) };
        // Drop tokenless terms (punctuation only): FTS5 MATCH errors on
        // them (C43). A query of only such terms matches nothing.
        let raw_terms: Vec<&str> = query.split_whitespace().collect();
        let terms: Vec<String> = raw_terms
            .iter()
            .filter(|t| t.chars().any(|c| c.is_alphanumeric()))
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect();
        if !raw_terms.is_empty() && terms.is_empty() {
            return Ok(Vec::new());
        }
        let (sql, args): (String, Vec<Box<dyn rusqlite::types::ToSql>>) = if terms.is_empty() {
            (
                "SELECT url, filename, download_id, size, completed_at FROM history \
                 WHERE NOT EXISTS (SELECT 1 FROM downloads d WHERE d.id = history.download_id AND d.private = 1) \
                 ORDER BY completed_at DESC, rowid DESC LIMIT ?"
                    .to_owned(),
                vec![Box::new(limit)],
            )
        } else {
            (
                "SELECT url, filename, download_id, size, completed_at FROM history \
                 WHERE history MATCH ? AND NOT EXISTS (SELECT 1 FROM downloads d WHERE d.id = history.download_id AND d.private = 1) \
                 ORDER BY completed_at DESC, rowid DESC LIMIT ?"
                    .to_owned(),
                vec![Box::new(terms.join(" ")), Box::new(limit)],
            )
        };
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
            Ok(HistoryRow {
                url: r.get(0)?,
                filename: r.get(1)?,
                download_id: r.get(2)?,
                size: r.get(3)?,
                completed_at: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Remove archived history rows. `cutoff_unix` (seconds) drops everything
    /// completed before it; `None` clears the whole table. Returns the number
    /// of rows removed.
    pub fn clear_history(&self, cutoff_unix: Option<i64>) -> Result<usize> {
        let removed = match cutoff_unix {
            // completed_at is stored in milliseconds (now_ms()).
            Some(cutoff) => self.conn.execute(
                "DELETE FROM history WHERE completed_at < ?1",
                params![cutoff.saturating_mul(1000)],
            )?,
            None => self.conn.execute("DELETE FROM history", [])?,
        };
        Ok(removed)
    }
}

fn map_download(r: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadRow> {
    let state_tag: String = r.get(10)?;
    let error_json: Option<String> = r.get(11)?;
    let mut error = error_json.and_then(|j| serde_json::from_str::<DmError>(&j).ok());
    let size: Option<i64> = r.get(8)?;
    let downloaded: i64 = r.get(9)?;
    let connections: i64 = r.get(21)?;
    let speed_limit_bps: i64 = r.get(22)?;
    // Unknown tags / corrupt numerics quarantine the row as Failed with a
    // visible error instead of aborting the whole list (C42).
    let pause_reason = match r.get::<_, String>(26)?.as_str() {
        "none" => PauseReason::None,
        "user" => PauseReason::User,
        "scheduler" => PauseReason::Scheduler,
        _ => PauseReason::User,
    };
    let pending_stop = match r.get::<_, String>(29)?.as_str() {
        "none" => PendingStop::None,
        "scheduler_pause" => PendingStop::SchedulerPause,
        "user_pause" => PendingStop::UserPause,
        "user_cancel" => PendingStop::UserCancel,
        _ => PendingStop::UserPause,
    };
    let known_state = matches!(
        state_tag.as_str(),
        "queued"
            | "probing"
            | "downloading"
            | "paused"
            | "merging"
            | "verifying"
            | "completed"
            | "failed"
            | "cancelled"
    );
    let corrupt = !known_state
        || downloaded < 0
        || size.is_some_and(|s| s < 0)
        || !(0..=32).contains(&connections)
        || speed_limit_bps < 0;
    let state = if corrupt {
        if error.is_none() {
            error = Some(DmError::new(
                "corrupt_row",
                "stored download row is invalid and was quarantined",
            ));
        }
        DownloadState::Failed
    } else {
        DownloadState::parse(&state_tag)
    };
    Ok(DownloadRow {
        id: r.get(0)?,
        url: r.get(1)?,
        final_url: r.get(2)?,
        referer: r.get(3)?,
        headers_json: r.get(4)?,
        cookies_ref: r.get(5)?,
        save_path: r.get(6)?,
        filename: r.get(7)?,
        size: size.map(|s| s.max(0)),
        downloaded: downloaded.max(0),
        state,
        error,
        category_id: r.get(12)?,
        queue_id: r.get(13)?,
        priority: r.get(14)?,
        position: r.get(15)?,
        checksum_expected: r.get(16)?,
        checksum_actual: r.get(17)?,
        source: r.get(18)?,
        etag: r.get(19)?,
        last_modified: r.get(20)?,
        connections: connections.clamp(0, 32),
        speed_limit_bps: speed_limit_bps.max(0),
        auto_start: r.get::<_, i64>(23)? != 0,
        created_at: r.get(24)?,
        updated_at: r.get(25)?,
        pause_reason,
        manual_start: r.get::<_, i64>(27)? != 0,
        generation: r.get(28)?,
        pending_stop,
        run_id: r.get(30)?,
        private: r.get::<_, i64>(31)? != 0,
    })
}

fn map_rule(r: &rusqlite::Row<'_>) -> rusqlite::Result<RuleRow> {
    Ok(RuleRow {
        id: r.get(0)?,
        name: r.get(1)?,
        pattern_type: r.get(2)?,
        pattern: r.get(3)?,
        category_id: r.get(4)?,
        queue_id: r.get(5)?,
        connections: r.get(6)?,
        speed_limit_bps: r.get(7)?,
        enabled: r.get::<_, i64>(8)? != 0,
        position: r.get(9)?,
        created_at: r.get(10)?,
    })
}

fn map_site(r: &rusqlite::Row<'_>) -> rusqlite::Result<SiteRow> {
    Ok(SiteRow {
        id: r.get(0)?,
        host: r.get(1)?,
        category_id: r.get(2)?,
        queue_id: r.get(3)?,
        referer: r.get(4)?,
        user_agent: r.get(5)?,
        proxy_id: r.get(6)?,
        connections: r.get(7)?,
        speed_limit_bps: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_download() -> (Store, DownloadRow) {
        let store = Store::open_in_memory().unwrap();
        let row = store
            .insert_download(&NewDownload::direct("https://example.com/f.zip", "/tmp"))
            .unwrap();
        (store, row)
    }

    #[test]
    fn update_state_cannot_complete_or_overwrite_completed() {
        let (store, row) = store_with_download();
        store
            .update_state(&row.id, DownloadState::Downloading)
            .unwrap();
        // History-free completion is forbidden (C37).
        assert!(store
            .update_state(&row.id, DownloadState::Completed)
            .is_err());
        store
            .conn
            .execute(
                "UPDATE downloads SET state='completed' WHERE id=?1",
                params![row.id],
            )
            .unwrap();
        assert!(store.update_state(&row.id, DownloadState::Paused).is_err());
        assert_eq!(
            store.get_download(&row.id).unwrap().unwrap().state,
            DownloadState::Completed
        );
    }

    #[test]
    fn private_flag_round_trips_and_update_url_keeps_segments() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        let mut nd = NewDownload::direct("https://example.com/old.zip?sig=1", "/tmp");
        nd.private = true;
        let row = store.insert_download(&nd).unwrap();
        assert!(row.private);
        store
            .set_meta(
                &row.id,
                Some("https://cdn.example.com/old.zip"),
                Some("old.zip"),
                Some(100),
                Some("etag1"),
                None,
            )
            .unwrap();
        store.update_progress(&row.id, 40, Some(100)).unwrap();
        store
            .replace_segments(
                &row.id,
                &[SegmentRow {
                    download_id: row.id.clone(),
                    idx: 0,
                    start: 0,
                    end: 100,
                    downloaded: 40,
                }],
            )
            .unwrap();
        store
            .set_error(&row.id, Some(&DmError::new("http_403", "expired")))
            .unwrap();
        // Failed state is refreshable; validators/error clear,
        // progress + segments survive.
        store
            .conn
            .execute(
                "UPDATE downloads SET state='failed' WHERE id=?1",
                params![row.id],
            )
            .unwrap();
        let updated = store
            .update_url(&row.id, "https://example.com/old.zip?sig=2")
            .unwrap();
        assert_eq!(updated.url, "https://example.com/old.zip?sig=2");
        assert!(updated.final_url.is_none() && updated.etag.is_none());
        assert!(updated.error.is_none() && updated.private);
        assert_eq!(updated.downloaded, 40);
        assert_eq!(store.list_segments(&row.id).unwrap().len(), 1);
        // Completed rows refuse refresh; missing rows are NotFound.
        store
            .conn
            .execute(
                "UPDATE downloads SET state='completed' WHERE id=?1",
                params![row.id],
            )
            .unwrap();
        assert!(store.update_url(&row.id, "https://example.com/x").is_err());
        assert!(matches!(
            store.update_url("missing", "https://example.com/x"),
            Err(StoreError::NotFound(_))
        ));
        // Private rows never enter history.
        store
            .record_history(&row.id, &row.url, "old.zip", Some(100))
            .unwrap();
        assert!(store.search_history("old", 10).unwrap().is_empty());
        // Checksum expectation set/clear.
        store
            .set_checksum_expected(&row.id, Some("sha256:abc"))
            .unwrap();
        assert_eq!(
            store
                .get_download(&row.id)
                .unwrap()
                .unwrap()
                .checksum_expected
                .as_deref(),
            Some("sha256:abc")
        );
        store.set_checksum_expected(&row.id, None).unwrap();
        assert!(store
            .get_download(&row.id)
            .unwrap()
            .unwrap()
            .checksum_expected
            .is_none());
    }

    #[test]
    fn insert_and_mutator_validation() {
        let (store, row) = store_with_download();
        let mut bad = NewDownload::direct("http:evil", "/tmp");
        assert!(store.insert_download(&bad).is_err());
        bad = NewDownload::direct("https://example.com/f", "/tmp");
        bad.connections = 999;
        assert!(store.insert_download(&bad).is_err());
        bad.connections = 4;
        bad.headers_json = Some("not json".into());
        assert!(store.insert_download(&bad).is_err());
        assert!(store.update_progress(&row.id, -1, None).is_err());
        assert!(store.update_progress("missing", 0, None).is_err());
        assert!(store.set_priority("missing", 1).is_err());
        assert!(store.set_transfer_options(&row.id, Some(0), None).is_err());
        assert!(store.set_transfer_options(&row.id, None, Some(-5)).is_err());
    }

    #[test]
    fn like_search_escapes_wildcards() {
        let (store, _row) = store_with_download();
        let pct = store
            .insert_download(&NewDownload::direct(
                "https://example.com/100%_done.zip",
                "/tmp",
            ))
            .unwrap();
        let filter = ListFilter {
            search: Some("%".into()),
            ..Default::default()
        };
        let hits = store.list_downloads(&filter).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, pct.id);
        assert_eq!(store.count_downloads(&filter).unwrap(), 1);
    }

    #[test]
    fn settings_validation_and_corrupt_getters() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.set_setting("max_parallel", "-1").is_err());
        assert!(store.set_setting("default_connections", "999").is_err());
        store.set_setting("max_parallel", "8").unwrap();
        assert_eq!(store.max_parallel().unwrap(), 8);
        store
            .conn
            .execute(
                "INSERT INTO settings(key,value) VALUES('max_parallel','abc') \
                 ON CONFLICT(key) DO UPDATE SET value='abc'",
                [],
            )
            .unwrap();
        assert!(store.max_parallel().is_err());
    }

    #[test]
    fn delete_queue_renumbers_and_missing_errors() {
        let (store, row) = store_with_download();
        let queue = store.create_queue("Later", 0).unwrap();
        let moved = store
            .insert_download(&{
                let mut nd = NewDownload::direct("https://example.com/g.zip", "/tmp");
                nd.queue_id = Some(queue.id.clone());
                nd
            })
            .unwrap();
        assert_eq!(moved.position, 0);
        store.delete_queue(&queue.id).unwrap();
        let after = store.get_download(&moved.id).unwrap().unwrap();
        assert_eq!(after.queue_id, row.queue_id);
        assert!(after.position > row.position);
        assert!(store.delete_queue("missing").is_err());
        assert!(store.create_queue("main", 0).is_err());
        assert!(store.create_queue("  ", 0).is_err());
        assert!(store.create_queue("Neg", -1).is_err());
    }

    #[test]
    fn segments_validation() {
        let (store, row) = store_with_download();
        let seg = |idx, start, end, downloaded| SegmentRow {
            download_id: row.id.clone(),
            idx,
            start,
            end,
            downloaded,
        };
        assert!(store
            .replace_segments(&row.id, &[seg(0, 500, 100, 0)])
            .is_err());
        assert!(store
            .replace_segments(&row.id, &[seg(0, 0, 100, 50), seg(1, 50, 150, 0)])
            .is_err());
        store
            .replace_segments(&row.id, &[seg(0, 0, 100, 100)])
            .unwrap();
        assert_eq!(store.list_segments(&row.id).unwrap().len(), 1);
        assert!(store.replace_segments("missing", &[]).is_err());
    }

    #[test]
    fn history_punctuation_query_and_validation() {
        let store = Store::open_in_memory().unwrap();
        store
            .record_history("dl1", "https://example.com/f.zip", "f.zip", Some(10))
            .unwrap();
        assert!(store.search_history("!!!", 10).unwrap().is_empty());
        assert_eq!(store.search_history("zip", 10).unwrap().len(), 1);
        assert!(store
            .record_history("dl2", "https://e/f", "f", Some(-1))
            .is_err());
    }

    #[test]
    fn site_normalisation_and_proxy_delete_nulls() {
        let store = Store::open_in_memory().unwrap();
        let proxy = store
            .create_proxy("P", "http", "127.0.0.1", 8080, None, None, true)
            .unwrap();
        assert!(store
            .create_proxy("Bad", "gopher", "h", -1, None, None, true)
            .is_err());
        store
            .upsert_site(
                "EXAMPLE.com.:8080",
                None,
                None,
                None,
                None,
                Some(&proxy.id),
                None,
                None,
            )
            .unwrap();
        let site = store.get_site("example.com").unwrap().unwrap();
        assert_eq!(site.proxy_id.as_deref(), Some(proxy.id.as_str()));
        store.delete_proxy(&proxy.id).unwrap();
        assert_eq!(
            store.get_site("example.com").unwrap().unwrap().proxy_id,
            None
        );
    }

    #[test]
    fn corrupt_row_quarantined_not_fatal() {
        let (store, row) = store_with_download();
        // Bypass triggers the way a manual DB edit could not, but an old
        // schema could: pause_reason has a CHECK, so corrupt via a value
        // the trigger does not cover.
        store
            .conn
            .execute_batch("DROP TRIGGER trg_downloads_valid_update;")
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE downloads SET downloaded=-5 WHERE id=?1",
                params![row.id],
            )
            .unwrap();
        let rows = store.list_downloads(&ListFilter::default()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, DownloadState::Failed);
        assert!(rows[0].error.is_some());
    }

    #[test]
    fn pending_stop_only_upgrades_and_recover_auto_start() {
        let (store, row) = store_with_download();
        store
            .conn
            .execute(
                "UPDATE downloads SET state='downloading', auto_start=0 WHERE id=?1",
                params![row.id],
            )
            .unwrap();
        let row = store.get_download(&row.id).unwrap().unwrap();
        let row = store
            .compare_and_set_pending_stop(&row.id, row.generation, PendingStop::UserCancel)
            .unwrap()
            .unwrap();
        let row = store
            .compare_and_set_pending_stop(&row.id, row.generation, PendingStop::UserPause)
            .unwrap()
            .unwrap();
        assert_eq!(row.pending_stop, PendingStop::UserCancel);
        // Clear the stop, then recover with auto-resume: queued + auto_start.
        store
            .conn
            .execute(
                "UPDATE downloads SET pending_stop='none' WHERE id=?1",
                params![row.id],
            )
            .unwrap();
        let row = store.get_download(&row.id).unwrap().unwrap();
        let recovered = store
            .recover_interrupted_download(&row.id, row.generation, true, false)
            .unwrap()
            .unwrap();
        assert_eq!(recovered.state, DownloadState::Queued);
        assert!(recovered.auto_start);
    }

    #[test]
    fn profile_case_duplicate_and_update_in_use() {
        let store = Store::open_in_memory().unwrap();
        let profile = store.create_bandwidth_profile("Fast", 1000).unwrap();
        assert!(store.create_bandwidth_profile("fast", 2000).is_err());
        let updated = store
            .update_bandwidth_profile(&profile.id, "Faster", 3000)
            .unwrap();
        assert_eq!(updated.speed_limit_bps, 3000);
    }

    #[test]
    fn corrupt_auto_resume_fails_safe_not_fatal() {
        let store = Store::open_in_memory().unwrap();
        store
            .conn
            .execute(
                "INSERT INTO settings(key,value) VALUES('auto_resume','banana')",
                [],
            )
            .unwrap();
        assert!(!store.auto_resume().unwrap());
        store.set_setting("auto_resume", "1").unwrap();
        assert!(store.auto_resume().unwrap());
    }

    #[test]
    fn foreign_sqlite_refused_without_mutation_and_symlink_refused() {
        let base = std::env::temp_dir().join(format!(
            "getrix-store-foreign-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let foreign = base.join("other.db");
        {
            let conn = rusqlite::Connection::open(&foreign).unwrap();
            conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
                .unwrap();
        }
        let before = std::fs::read(&foreign).unwrap();
        assert!(Store::open(&foreign).is_err());
        assert_eq!(
            std::fs::read(&foreign).unwrap(),
            before,
            "foreign DB mutated"
        );
        assert!(!base.join("other.db-wal").exists(), "wal sidecar created");
        #[cfg(unix)]
        {
            let link = base.join("link.db");
            std::os::unix::fs::symlink(&foreign, &link).unwrap();
            assert!(Store::open(&link).is_err());
            // Fresh DB is owner-only from creation.
            let fresh = base.join("fresh.db");
            let store = Store::open(&fresh).unwrap();
            drop(store);
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn open_non_database_and_missing_dir_are_plain_language() {
        let base = std::env::temp_dir().join(format!(
            "getrix-store-open-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let bogus = base.join("getrix.db");
        std::fs::write(&bogus, b"this is not a sqlite database at all........").unwrap();
        let err = match Store::open(&bogus) {
            Ok(_) => panic!("non-database file must be refused"),
            Err(e) => e,
        };
        let text = err.to_string();
        assert!(
            text.contains("damaged") || text.contains("integrity"),
            "{text}"
        );
        assert_eq!(err.to_dm_error().code, "database_corrupt");
        assert!(!err.to_dm_error().retryable);

        let missing = base.join("no-such-dir").join("getrix.db");
        let err = match Store::open(&missing) {
            Ok(_) => panic!("missing directory must be refused"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("could not open its database"),
            "{err}"
        );
        assert_eq!(err.to_dm_error().code, "database_unavailable");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn wal_sidecars_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "getrix-store-wal-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let db = base.join("getrix.db");
        let store = Store::open(&db).unwrap();
        store.set_setting("probe", "1").unwrap();
        for suffix in ["", "-wal"] {
            let mut path = db.as_os_str().to_owned();
            path.push(suffix);
            let mode = std::fs::metadata(std::path::PathBuf::from(path))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "suffix {suffix}");
        }
        drop(store);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn new_id_random_format() {
        let a = new_id("dl");
        let b = new_id("dl");
        assert_ne!(a, b);
        assert!(a.starts_with("dl_"));
        assert_eq!(a.len(), 3 + 32);
    }
}
