//! Swappable BitTorrent backend boundary. The application uses the librqbit
//! adapter for managed torrents; full queue and UI integration remains in progress.
#[cfg(all(feature = "experimental-rqbit-memory", target_os = "linux"))]
pub mod experimental_durable_adapter;
#[cfg(all(feature = "experimental-rqbit-memory", target_os = "linux"))]
pub mod experimental_durable_store;
#[cfg(all(feature = "experimental-rqbit-memory", target_os = "linux"))]
pub mod experimental_guarded_tree;
#[cfg(feature = "experimental-rqbit-memory")]
pub mod experimental_memory;
#[cfg(feature = "experimental-rqbit-memory")]
pub mod experimental_piece_store;
#[cfg(feature = "experimental-rqbit-memory")]
pub mod experimental_scratch;
#[cfg(all(feature = "experimental-rqbit-memory", target_os = "linux"))]
pub mod experimental_stable_root;
#[cfg(feature = "experimental-rqbit-memory")]
pub mod experimental_verified_source;
pub mod magnet;
pub mod magnet_metadata;
pub mod magnet_peer;
pub mod metainfo;
/// Non-integrated private tracker transition and peer provenance guard.
pub mod private_failover;
#[cfg(all(
    feature = "rqbit",
    any(target_os = "linux", target_os = "macos", target_os = "android", windows)
))]
pub mod rqbit_backend;
#[cfg(not(all(
    feature = "rqbit",
    any(target_os = "linux", target_os = "macos", target_os = "android", windows)
)))]
#[path = "rqbit_backend_stub.rs"]
pub mod rqbit_backend;
#[cfg(all(feature = "rqbit", target_os = "linux"))]
pub mod safe_storage_linux;
#[cfg(all(feature = "rqbit", target_os = "macos"))]
#[path = "safe_storage_linux.rs"]
pub mod safe_storage_macos;
#[cfg(all(feature = "rqbit", target_os = "android"))]
pub mod safe_storage_android;
#[cfg(all(feature = "rqbit", windows))]
pub mod safe_storage_windows;
pub mod security;
pub mod selection;
/// Play-before-download helpers: media classification, subtitle
/// pairing and HTTP range parsing for the stream endpoint.
pub mod streaming;
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::PathBuf};
#[derive(Debug, thiserror::Error, Serialize, Clone, PartialEq, Eq)]
pub enum TorrentError {
    #[error("{0}")]
    Rejected(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Failed(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorrentSource {
    Magnet(String),
    Metainfo(Vec<u8>),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddOptions {
    pub save_path: PathBuf,
    pub paused: bool,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FilePriority {
    Skip,
    Normal,
    High,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TorrentFile {
    pub index: usize,
    pub path: Vec<String>,
    pub length: u64,
    pub downloaded: u64,
    pub priority: FilePriority,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TorrentMetadata {
    pub name: String,
    pub infohash_v1: [u8; 20],
    pub total_size: u64,
    pub piece_length: u64,
    pub files: Vec<TorrentFile>,
}
/// Validated preview that can be consumed by `add_resolved` without fetching
/// magnet metadata again. Resolving can contact peers and trackers but does
/// not create payload storage or add a managed job.
#[derive(Debug)]
pub struct ResolvedTorrent {
    pub(crate) metainfo: Vec<u8>,
    pub(crate) trackers: Vec<String>,
    pub(crate) peers: Vec<SocketAddr>,
    pub(crate) metadata: TorrentMetadata,
}
impl ResolvedTorrent {
    pub fn metadata(&self) -> &TorrentMetadata {
        &self.metadata
    }
    pub fn metainfo(&self) -> &[u8] {
        &self.metainfo
    }
    /// Additional tracker URLs supplied by a magnet, not metainfo tiers.
    pub fn magnet_trackers(&self) -> &[String] {
        &self.trackers
    }
    /// Ephemeral addresses seen during discovery; not a persistent peer list.
    pub fn discovered_peers(&self) -> &[SocketAddr] {
        &self.peers
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TorrentState {
    FetchingMetadata,
    Checking,
    Downloading,
    Seeding,
    Paused,
    Error,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TorrentStats {
    pub state: TorrentState,
    pub downloaded: u64,
    pub uploaded: u64,
    pub down_speed: u64,
    pub up_speed: u64,
    pub peers: u32,
    pub error: Option<String>,
}
/// A snapshot of hash-verified pieces, not downloaded or in-flight blocks.
/// Bit `7 - (index % 8)` in byte `index / 8` represents a piece; unused
/// trailing bits are zero. None is returned while verification is unavailable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TorrentPieces {
    pub count: usize,
    pub verified: Vec<u8>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TorrentPeer {
    pub address: SocketAddr,
    pub client: Option<String>,
    /// Untrusted peer-reported piece availability, unknown before a bitfield or have.
    pub pieces_have: Option<u32>,
    pub pieces_total: u32,
    /// Transport when known (for example tcp or uTP).
    pub transport: Option<String>,
    /// Engine's latest interest state; incoming peers initially assume true.
    pub peer_interested: Option<bool>,
    /// Whether the remote peer is choking our requests; initially true.
    pub peer_choking_us: Option<bool>,
    /// None means the backend cannot provide this measurement.
    pub down_speed: Option<u64>,
    pub up_speed: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TorrentTracker {
    pub url: String,
    pub tier: u32,
    pub enabled: bool,
    pub status: Option<String>,
    /// Tracker-reported counts, not independently verified.
    pub seeders: Option<u64>,
    pub leechers: Option<u64>,
    /// Local observation time (seconds since Unix epoch), if the clock permits.
    pub last_announce_unix: Option<u64>,
}
/// Bytes per second; zero means unlimited. A backend limit alone does not
/// implement the application-wide combined HTTP/media/torrent budget.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TorrentLimits {
    pub download_bps: u64,
    pub upload_bps: u64,
}
/// Handles remain valid until removal. Implementations must validate hostile
/// metadata before storage and confine reads, writes, recheck and deletion.
pub trait TorrentBackend: Send + Sync {
    fn add(&self, source: TorrentSource, options: AddOptions) -> Result<String, TorrentError>;
    /// Resolving performs network discovery for magnets, but creates no job or files.
    fn resolve(&self, _source: TorrentSource) -> Result<ResolvedTorrent, TorrentError> {
        Err(TorrentError::Unavailable(
            "metadata preview unsupported".into(),
        ))
    }
    /// Adds a previously resolved preview; the implementation must revalidate
    /// it before starting filesystem or network operations.
    fn add_resolved(
        &self,
        _resolved: ResolvedTorrent,
        _options: AddOptions,
    ) -> Result<String, TorrentError> {
        Err(TorrentError::Unavailable("resolved add unsupported".into()))
    }
    /// Select files and priorities before the torrent starts. This controls
    /// piece requests; it does not promise selected-only disk allocation.
    fn add_resolved_selected(
        &self,
        _resolved: ResolvedTorrent,
        _options: AddOptions,
        _priorities: &[FilePriority],
    ) -> Result<String, TorrentError> {
        Err(TorrentError::Unavailable(
            "initial file selection unsupported".into(),
        ))
    }
    fn metadata(&self, id: &str) -> Result<Option<TorrentMetadata>, TorrentError>;
    fn set_file_priorities(
        &self,
        id: &str,
        priorities: &[FilePriority],
    ) -> Result<(), TorrentError>;
    /// Prefer ascending pieces within each priority-ordered file. In-flight
    /// requests and peer availability can still change completion order.
    fn set_sequential(&self, _id: &str, _sequential: bool) -> Result<(), TorrentError> {
        Err(TorrentError::Unavailable(
            "sequential mode unsupported".into(),
        ))
    }
    fn pause(&self, id: &str) -> Result<(), TorrentError>;
    fn resume(&self, id: &str) -> Result<(), TorrentError>;
    fn recheck(&self, id: &str) -> Result<(), TorrentError>;
    fn remove(&self, id: &str, delete_files: bool) -> Result<(), TorrentError>;
    fn set_global_limits(&self, limits: TorrentLimits) -> Result<(), TorrentError>;
    fn set_torrent_limits(&self, id: &str, limits: TorrentLimits) -> Result<(), TorrentError>;
    fn stats(&self, id: &str) -> Result<TorrentStats, TorrentError>;
    fn pieces(&self, id: &str) -> Result<Option<TorrentPieces>, TorrentError>;
    fn peers(&self, id: &str) -> Result<Vec<TorrentPeer>, TorrentError>;
    fn trackers(&self, id: &str) -> Result<Vec<TorrentTracker>, TorrentError>;
    /// Add a tracker to a paused in-memory job. Persistence is the caller's responsibility.
    fn add_tracker(&self, _id: &str, _url: &str) -> Result<(), TorrentError> {
        Err(TorrentError::Unavailable(
            "adding trackers unsupported".into(),
        ))
    }
    /// Remove a tracker from a paused in-memory job. Persistence is the caller's responsibility.
    fn remove_tracker(&self, _id: &str, _url: &str) -> Result<(), TorrentError> {
        Err(TorrentError::Unavailable(
            "removing trackers unsupported".into(),
        ))
    }
    /// Request a rate-limited wakeup of the active tracker monitors.
    fn reannounce(&self, _id: &str) -> Result<(), TorrentError> {
        Err(TorrentError::Unavailable(
            "manual reannounce unsupported".into(),
        ))
    }
}

#[cfg(any(feature = "rqbit", feature = "experimental-rqbit-memory"))]
fn piece_snapshot(handle: &librqbit::ManagedTorrent, count: usize) -> Option<TorrentPieces> {
    let mut verified = handle.getrix_verified_pieces()?;
    verified.truncate(count.div_ceil(8));
    if verified.len() != count.div_ceil(8) {
        return None;
    }
    let remainder = count & 7;
    if remainder != 0 {
        if let Some(last) = verified.last_mut() {
            *last &= 0xff << (8 - remainder);
        }
    }
    Some(TorrentPieces { count, verified })
}
