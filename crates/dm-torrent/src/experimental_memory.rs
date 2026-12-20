//! Volatile loopback-only laboratory adapter. Never writes user files and is
//! not integrated with Getrix; no production discovery, resume or publication.
use crate::{
    metainfo, AddOptions, FilePriority, TorrentBackend, TorrentError, TorrentFile, TorrentLimits,
    TorrentMetadata, TorrentPeer, TorrentPieces, TorrentSource, TorrentState, TorrentStats,
    TorrentTracker,
};
use anyhow::{bail, Context};
use librqbit::{
    storage::{StorageFactory, StorageFactoryExt, TorrentStorage},
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerOptions, ManagedTorrent,
    ManagedTorrentShared, Session, SessionOptions, TorrentMetadata as RqMetadata,
    TorrentStatsState,
};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
const MAX_MEMORY: u64 = 32 * 1024 * 1024;
const MAX_TORRENTS: usize = 128;
const MAX_METADATA_BYTES: usize = 8 * 1024 * 1024;
type Data = Arc<Mutex<Vec<Vec<u8>>>>;
#[derive(Clone)]
struct Factory {
    data: Data,
}
struct Storage {
    data: Data,
}
impl StorageFactory for Factory {
    type Storage = Storage;
    fn create(&self, _: &ManagedTorrentShared, metadata: &RqMetadata) -> anyhow::Result<Storage> {
        let mut torrent = b"d4:info".to_vec();
        torrent.extend_from_slice(&metadata.info_bytes);
        torrent.push(b'e');
        let info = metainfo::validate(&torrent).map_err(|e| anyhow::anyhow!(e))?;
        if info.total_size > MAX_MEMORY {
            bail!("lab memory limit exceeded");
        }
        Ok(Storage {
            data: self.data.clone(),
        })
    }
    fn clone_box(&self) -> librqbit::storage::BoxStorageFactory {
        self.clone().boxed()
    }
}
impl TorrentStorage for Storage {
    fn init(&mut self, _: &ManagedTorrentShared, metadata: &RqMetadata) -> anyhow::Result<()> {
        let mut files = self.data.lock().unwrap_or_else(|e| e.into_inner());
        if files.is_empty() {
            for info in &metadata.file_infos {
                files.push(vec![0; usize::try_from(info.len)?]);
            }
        } else if files.len() != metadata.file_infos.len()
            || files
                .iter()
                .zip(&metadata.file_infos)
                .any(|(a, b)| a.len() as u64 != b.len)
        {
            bail!("seed lengths mismatch");
        }
        Ok(())
    }
    fn pread_exact(&self, id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let files = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let file = files.get(id).context("unknown file")?;
        let start = usize::try_from(offset)?;
        let end = start.checked_add(buf.len()).context("offset overflow")?;
        buf.copy_from_slice(file.get(start..end).context("read outside file")?);
        Ok(())
    }
    fn pwrite_all(&self, id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        let mut files = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let file = files.get_mut(id).context("unknown file")?;
        let start = usize::try_from(offset)?;
        let end = start.checked_add(buf.len()).context("offset overflow")?;
        file.get_mut(start..end)
            .context("write outside file")?
            .copy_from_slice(buf);
        Ok(())
    }
    fn remove_file(&self, _: usize, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    fn remove_directory_if_empty(&self, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    fn ensure_file_length(&self, id: usize, len: u64) -> anyhow::Result<()> {
        if self
            .data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .context("unknown file")?
            .len() as u64
            != len
        {
            bail!("unexpected length");
        }
        Ok(())
    }
    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(Self {
            data: self.data.clone(),
        }))
    }
}
struct Entry {
    handle: Arc<ManagedTorrent>,
    layout: metainfo::Metainfo,
    hash: [u8; 20],
    data: Data,
    priorities: Vec<FilePriority>,
    metainfo: Vec<u8>,
}
pub struct MemoryBackend {
    runtime: tokio::runtime::Runtime,
    session: Arc<Session>,
    entries: Mutex<HashMap<String, Entry>>,
    peers: Vec<SocketAddr>,
    seed: Mutex<Option<Vec<Vec<u8>>>>,
    operation: Mutex<()>,
}
fn failed(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
fn unsupported() -> TorrentError {
    TorrentError::Unavailable("unsupported by loopback laboratory adapter".into())
}
impl MemoryBackend {
    pub fn new(peers: Vec<SocketAddr>, seed: Option<Vec<Vec<u8>>>) -> Result<Self, TorrentError> {
        if seed.as_ref().is_some_and(|files| {
            files
                .iter()
                .try_fold(0u64, |sum, file| sum.checked_add(file.len() as u64))
                .is_none_or(|total| total > MAX_MEMORY)
        }) {
            return Err(TorrentError::Rejected(
                "lab seed memory limit exceeded".into(),
            ));
        }
        if peers
            .iter()
            .any(|a| !a.is_ipv4() || !a.ip().is_loopback() || a.port() == 0)
        {
            return Err(TorrentError::Rejected("lab peers must be loopback".into()));
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(failed)?;
        // Peer exchange can introduce addresses not present in initial_peers.
        // Install an engine-level allowlist, not just an input check, before
        // starting the session. This also filters inbound peers.
        use std::io::Write;
        let mut allowlist = tempfile::NamedTempFile::new().map_err(failed)?;
        allowlist
            .write_all(b"loopback:127.0.0.0-127.255.255.255\n")
            .map_err(failed)?;
        allowlist.flush().map_err(failed)?;
        let allowlist_url = url::Url::from_file_path(allowlist.path())
            .map_err(|_| failed("cannot encode temporary allowlist path"))?
            .to_string();
        let options = SessionOptions {
            allowlist_url: Some(allowlist_url),
            peer_limit: Some(32),
            dht: None,
            disable_trackers: true,
            disable_local_service_discovery: true,
            ipv4_only: true,
            listen: Some(ListenerOptions {
                listen_addr: ([127, 0, 0, 1], 0).into(),
                ipv4_only: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let session = runtime
            .block_on(Session::new_with_opts(".".into(), options))
            .map_err(failed)?;
        Ok(Self {
            runtime,
            session,
            entries: Mutex::new(HashMap::new()),
            peers,
            seed: Mutex::new(seed),
            operation: Mutex::new(()),
        })
    }
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.session.listen_addr()
    }
    pub fn data(&self, id: &str) -> Result<Vec<Vec<u8>>, TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let e = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        let data = e.data.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Ok(data)
    }
    /// Deliberately damage volatile lab data to exercise recheck/repair tests.
    pub fn corrupt_for_test(
        &self,
        id: &str,
        file: usize,
        offset: usize,
    ) -> Result<(), TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        if !entry.handle.is_paused() {
            return Err(TorrentError::Rejected(
                "pause before corrupting lab data".into(),
            ));
        }
        let mut data = entry.data.lock().unwrap_or_else(|e| e.into_inner());
        let byte = data
            .get_mut(file)
            .and_then(|f| f.get_mut(offset))
            .ok_or_else(|| TorrentError::Rejected("invalid byte".into()))?;
        *byte ^= 0xff;
        Ok(())
    }
    fn handle(&self, id: &str) -> Result<Arc<ManagedTorrent>, TorrentError> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|e| e.handle.clone())
            .ok_or_else(|| TorrentError::NotFound(id.into()))
    }
}
impl TorrentBackend for MemoryBackend {
    fn add(&self, source: TorrentSource, options: AddOptions) -> Result<String, TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = match source {
            TorrentSource::Metainfo(b) => b,
            TorrentSource::Magnet(uri) => {
                let hash = crate::magnet::v1_infohash(&uri)?;
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut found = None;
                for addr in &self.peers {
                    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if let Ok((raw, _)) = crate::magnet_peer::fetch_from_peer(
                        *addr,
                        hash,
                        *b"-GT0001-abcdefghijkl",
                        left,
                        &|candidate| {
                            candidate.is_ipv4()
                                && candidate.ip().is_loopback()
                                && candidate.port() != 0
                        },
                    ) {
                        found = Some(raw);
                        break;
                    }
                }
                let raw = found.ok_or_else(|| failed("no usable metadata peer"))?;
                let mut b = b"d4:info".to_vec();
                b.extend_from_slice(&raw);
                b.push(b'e');
                b
            }
        };
        let (layout, hash) = metainfo::validate_with_infohash(&bytes)?;
        {
            // The operation mutex makes this aggregate reservation atomic
            // with add/remove/recheck. This is a payload budget, not a bound
            // on engine, metadata expansion, clones returned to callers, or RSS.
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let used = entries
                .values()
                .try_fold(0u64, |n, e| n.checked_add(e.layout.total_size))
                .ok_or_else(|| failed("lab budget overflow"))?;
            let metadata_used = entries
                .values()
                .try_fold(0usize, |n, e| n.checked_add(e.metainfo.len()))
                .ok_or_else(|| failed("lab metadata budget overflow"))?;
            if entries.len() >= MAX_TORRENTS
                || used
                    .checked_add(layout.total_size)
                    .is_none_or(|n| n > MAX_MEMORY)
                || metadata_used
                    .checked_add(bytes.len())
                    .is_none_or(|n| n > MAX_METADATA_BYTES)
            {
                return Err(TorrentError::Rejected(
                    "lab aggregate memory budget exceeded".into(),
                ));
            }
            if entries.values().any(|e| e.hash == hash) {
                return Err(TorrentError::Rejected("already managed".into()));
            }
        }
        // Reject invalid initial seed shapes before consuming them.
        if self
            .seed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|files| {
                !files.is_empty()
                    && (files.len() != layout.files.len()
                        || files
                            .iter()
                            .zip(&layout.files)
                            .any(|(bytes, info)| bytes.len() as u64 != info.length))
            })
        {
            return Err(TorrentError::Rejected("seed lengths mismatch".into()));
        }
        let data = Arc::new(Mutex::new(
            self.seed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_default(),
        ));
        let opts = AddTorrentOptions {
            paused: options.paused,
            overwrite: true,
            disable_trackers: true,
            initial_peers: Some(self.peers.clone()),
            storage_factory: Some(Factory { data: data.clone() }.boxed()),
            ..Default::default()
        };
        let metainfo = bytes.clone();
        let added = self
            .runtime
            .block_on(
                self.session
                    .add_torrent(AddTorrent::from_bytes(bytes), Some(opts)),
            )
            .map_err(failed)?;
        let handle = match added {
            AddTorrentResponse::Added(_, h) => h,
            AddTorrentResponse::AlreadyManaged(_, _) => {
                return Err(TorrentError::Rejected("already managed".into()))
            }
            AddTorrentResponse::ListOnly(_) => return Err(failed("unexpected list-only response")),
        };
        let id = handle.id().to_string();
        let priorities = vec![FilePriority::Normal; layout.files.len()];
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id.clone(),
                Entry {
                    handle,
                    layout,
                    hash,
                    data,
                    priorities,
                    metainfo,
                },
            );
        Ok(id)
    }
    fn metadata(&self, id: &str) -> Result<Option<TorrentMetadata>, TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let e = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        let stats = e.handle.stats();
        let files = e
            .layout
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| TorrentFile {
                index: i,
                path: f.path.clone(),
                length: f.length,
                downloaded: stats.file_progress.get(i).copied().unwrap_or(0),
                priority: e.priorities[i],
            })
            .collect();
        Ok(Some(TorrentMetadata {
            name: e.layout.name.clone(),
            infohash_v1: e.hash,
            total_size: e.layout.total_size,
            piece_length: e.layout.piece_length,
            files,
        }))
    }
    fn set_file_priorities(
        &self,
        id: &str,
        priorities: &[FilePriority],
    ) -> Result<(), TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let e = entries
            .get_mut(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        if priorities.len() != e.priorities.len()
            || priorities.contains(&FilePriority::High)
            || priorities.iter().all(|p| *p == FilePriority::Skip)
        {
            return Err(TorrentError::Rejected(
                "unsupported priority selection".into(),
            ));
        }
        let selected = priorities
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (*p != FilePriority::Skip).then_some(i))
            .collect::<HashSet<_>>();
        self.runtime
            .block_on(self.session.update_only_files(&e.handle, &selected))
            .map_err(failed)?;
        e.priorities = priorities.to_vec();
        Ok(())
    }
    fn pause(&self, id: &str) -> Result<(), TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        self.runtime
            .block_on(self.session.pause(&self.handle(id)?))
            .map_err(failed)
    }
    fn resume(&self, id: &str) -> Result<(), TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        self.runtime
            .block_on(self.session.unpause(&self.handle(id)?))
            .map_err(failed)
    }
    fn recheck(&self, id: &str) -> Result<(), TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        let old_id = entry.handle.id();
        let paused = entry.handle.is_paused();
        let selected = entry
            .priorities
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (*p != FilePriority::Skip).then_some(i))
            .collect();
        let opts = AddTorrentOptions {
            paused,
            overwrite: true,
            disable_trackers: true,
            initial_peers: Some(self.peers.clone()),
            storage_factory: Some(
                Factory {
                    data: entry.data.clone(),
                }
                .boxed(),
            ),
            preferred_id: Some(old_id),
            only_files: Some(selected),
            ..Default::default()
        };
        let metainfo = entry.metainfo.clone();
        self.runtime
            .block_on(
                self.session
                    .delete(librqbit::api::TorrentIdOrHash::Id(old_id), false),
            )
            .map_err(failed)?;
        // Once delete succeeds, never leave a stale handle visible on failure.
        let added = self.runtime.block_on(
            self.session
                .add_torrent(AddTorrent::from_bytes(metainfo), Some(opts)),
        );
        match added {
            Ok(AddTorrentResponse::Added(_, handle)) => match entries.get_mut(id) {
                Some(entry) => {
                    entry.handle = handle;
                    Ok(())
                }
                None => Err(failed("torrent entry vanished during recheck")),
            },
            Ok(_) => {
                entries.remove(id);
                Err(failed("unexpected recheck add response"))
            }
            Err(error) => {
                entries.remove(id);
                Err(failed(error))
            }
        }
    }
    fn remove(&self, id: &str, delete: bool) -> Result<(), TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let e = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        self.runtime
            .block_on(
                self.session
                    .delete(librqbit::api::TorrentIdOrHash::Id(e.handle.id()), delete),
            )
            .map_err(failed)?;
        entries.remove(id);
        Ok(())
    }
    fn set_global_limits(&self, limits: TorrentLimits) -> Result<(), TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        fn rate(n: u64) -> Result<Option<std::num::NonZeroU32>, TorrentError> {
            if n > 0 && n < 16384 {
                return Err(TorrentError::Rejected(
                    "lab limit must allow a peer block".into(),
                ));
            }
            Ok(std::num::NonZeroU32::new(u32::try_from(n).map_err(failed)?))
        }
        let down = rate(limits.download_bps)?;
        let up = rate(limits.upload_bps)?;
        self.session.ratelimits.set_download_bps(down);
        self.session.ratelimits.set_upload_bps(up);
        Ok(())
    }
    fn set_torrent_limits(&self, _: &str, _: TorrentLimits) -> Result<(), TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        Err(unsupported())
    }
    fn stats(&self, id: &str) -> Result<TorrentStats, TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let stats = self.handle(id)?.stats();
        let state = match stats.state {
            TorrentStatsState::Paused => TorrentState::Paused,
            TorrentStatsState::Initializing { .. } => TorrentState::Checking,
            TorrentStatsState::Live if stats.finished => TorrentState::Seeding,
            TorrentStatsState::Live => TorrentState::Downloading,
            TorrentStatsState::Error => TorrentState::Error,
        };
        let (down_speed, up_speed, peers) = stats
            .live
            .as_ref()
            .map(|l| {
                (
                    l.download_speed.as_bytes(),
                    l.upload_speed.as_bytes(),
                    l.snapshot.peer_stats.live,
                )
            })
            .unwrap_or_default();
        Ok(TorrentStats {
            state,
            downloaded: if state == TorrentState::Checking {
                0
            } else {
                stats.progress_bytes
            },
            uploaded: stats.uploaded_bytes,
            down_speed,
            up_speed,
            peers,
            error: stats.error,
        })
    }
    fn pieces(&self, id: &str) -> Result<Option<TorrentPieces>, TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        Ok(crate::piece_snapshot(
            &entry.handle,
            entry.layout.pieces.len(),
        ))
    }
    fn peers(&self, id: &str) -> Result<Vec<TorrentPeer>, TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let handle = self.handle(id)?;
        let Some(live) = handle.live() else {
            return Ok(Vec::new());
        };
        let mut peers = Vec::new();
        let pieces_total = handle
            .with_metadata(|m| m.info.lengths().total_pieces())
            .map_err(failed)?;
        for (addr, peer) in live.per_peer_stats_snapshot(Default::default()).peers {
            let address = addr.parse().map_err(failed)?;
            peers.push(TorrentPeer {
                address,
                client: peer.client_name,
                pieces_have: peer.getrix_have_pieces,
                pieces_total,
                transport: peer.conn_kind.map(|kind| kind.to_string()),
                peer_interested: peer.getrix_peer_interested,
                peer_choking_us: peer.getrix_peer_choking_us,
                down_speed: None,
                up_speed: None,
            });
        }
        peers.sort_unstable_by_key(|p| p.address);
        Ok(peers)
    }
    fn trackers(&self, id: &str) -> Result<Vec<TorrentTracker>, TorrentError> {
        let _operation = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        // Trackers are forcibly disabled throughout this isolated laboratory.
        self.handle(id)?;
        Ok(Vec::new())
    }
}
