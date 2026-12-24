//! No-torrent stub backend for platforms/flavors where BitTorrent
//! is removed (iOS App Store, Guideline 5.2.3). Same API surface
//! as the librqbit backend; every operation is unavailable and no
//! torrent engine code is compiled in.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use crate::{
    AddOptions, FilePriority, TorrentBackend, TorrentError, TorrentLimits, TorrentMetadata,
    TorrentPeer, TorrentPieces, TorrentSource, TorrentStats, TorrentTracker,
};

pub trait GetrixDownloadBudget: Send + Sync {
    fn acquire(&self, bytes: u32) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

pub struct RqbitBackend;

fn unavailable<T>() -> Result<T, TorrentError> {
    Err(TorrentError::Unavailable(
        "Torrents aren't available in this version of Getrix.".into(),
    ))
}

impl RqbitBackend {
    pub fn with_network_options_and_proxy(
        _peers: Vec<SocketAddr>,
        _budget: Option<Arc<dyn GetrixDownloadBudget>>,
        _listen_port: u16,
        _dht_enabled: bool,
        _proxy: Option<String>,
    ) -> Result<Self, TorrentError> {
        unavailable()
    }
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        None
    }
}

pub fn validate_tracker_addition(
    _metainfo: &[u8],
    _additional: &[String],
    _value: &str,
) -> Result<String, TorrentError> {
    unavailable()
}

pub fn prepare_tracker_removal(
    _metainfo: &[u8],
    _additional: &[String],
    _value: &str,
) -> Result<(String, Vec<u8>, Vec<String>), TorrentError> {
    unavailable()
}

impl TorrentBackend for RqbitBackend {
    fn add(&self, _s: TorrentSource, _o: AddOptions) -> Result<String, TorrentError> {
        unavailable()
    }
    fn metadata(&self, _id: &str) -> Result<Option<TorrentMetadata>, TorrentError> {
        unavailable()
    }
    fn set_file_priorities(&self, _id: &str, _p: &[FilePriority]) -> Result<(), TorrentError> {
        unavailable()
    }
    fn pause(&self, _id: &str) -> Result<(), TorrentError> {
        unavailable()
    }
    fn resume(&self, _id: &str) -> Result<(), TorrentError> {
        unavailable()
    }
    fn recheck(&self, _id: &str) -> Result<(), TorrentError> {
        unavailable()
    }
    fn remove(&self, _id: &str, _d: bool) -> Result<(), TorrentError> {
        unavailable()
    }
    fn set_global_limits(&self, _l: TorrentLimits) -> Result<(), TorrentError> {
        unavailable()
    }
    fn set_torrent_limits(&self, _id: &str, _l: TorrentLimits) -> Result<(), TorrentError> {
        unavailable()
    }
    fn stats(&self, _id: &str) -> Result<TorrentStats, TorrentError> {
        unavailable()
    }
    fn pieces(&self, _id: &str) -> Result<Option<TorrentPieces>, TorrentError> {
        unavailable()
    }
    fn peers(&self, _id: &str) -> Result<Vec<TorrentPeer>, TorrentError> {
        unavailable()
    }
    fn trackers(&self, _id: &str) -> Result<Vec<TorrentTracker>, TorrentError> {
        unavailable()
    }
}

pub struct BlockingFileStream;
impl BlockingFileStream {
    pub fn len(&self) -> u64 { 0 }
    pub fn is_empty(&self) -> bool { true }
}
impl std::io::Read for BlockingFileStream {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> { Ok(0) }
}
impl std::io::Seek for BlockingFileStream {
    fn seek(&mut self, _pos: std::io::SeekFrom) -> std::io::Result<u64> { Ok(0) }
}

impl RqbitBackend {
    pub fn open_file_stream(&self, _id: &str, _i: usize) -> Result<BlockingFileStream, TorrentError> { unavailable() }
    pub fn pause_many(&self, _ids: &[String]) -> Result<Vec<Result<(), TorrentError>>, TorrentError> { unavailable() }
    pub fn add_resolved_configured(&self, _r: crate::ResolvedTorrent, _o: AddOptions, _p: &[FilePriority], _l: TorrentLimits, _s: bool, _b: Option<Arc<dyn GetrixDownloadBudget>>) -> Result<String, TorrentError> { unavailable() }
    pub fn sequential(&self, _id: &str) -> Result<bool, TorrentError> { unavailable() }
    pub fn torrent_limits(&self, _id: &str) -> Result<TorrentLimits, TorrentError> { unavailable() }
    pub fn restore_verified_with_budget(&self, _raw: Vec<u8>, _h: [u8; 20], _t: &[String], _o: AddOptions, _p: &[FilePriority], _s: bool, _l: TorrentLimits, _b: Option<Arc<dyn GetrixDownloadBudget>>) -> Result<String, TorrentError> { unavailable() }
}
