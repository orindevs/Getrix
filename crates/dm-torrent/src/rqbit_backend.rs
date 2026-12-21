//! librqbit-backed torrent engine with Getrix-owned file callbacks.
//! The application uses this backend for managed torrents. See SECURITY.md for
//! the accepted same-user race, and platform status for unverified operating systems.
#[cfg(target_os = "linux")]
use crate::safe_storage_linux::{SafeFactory, SafeFiles};
#[cfg(target_os = "macos")]
use crate::safe_storage_macos::{SafeFactory, SafeFiles};
#[cfg(target_os = "android")]
use crate::safe_storage_android::{SafeFactory, SafeFiles};
#[cfg(windows)]
use crate::safe_storage_windows::{SafeFactory, SafeFiles};
use crate::{
    metainfo, AddOptions, FilePriority, ResolvedTorrent, TorrentBackend, TorrentError, TorrentFile,
    TorrentLimits, TorrentMetadata, TorrentPeer, TorrentPieces, TorrentSource, TorrentState,
    TorrentStats, TorrentTracker,
};
pub use librqbit::limits::GetrixDownloadBudget;
use librqbit::{
    storage::StorageFactoryExt, AddTorrent, AddTorrentOptions, AddTorrentResponse,
    ConnectionOptions, ListenerOptions, ManagedTorrent, Session, SessionOptions,
    TorrentStatsState,
};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    net::SocketAddr,
    num::NonZeroU32,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};
fn fail(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
/// librqbit's session working directory. Desktop keeps the historic
/// "." (persistence is disabled; storage is factory-owned). Android's
/// process cwd is "/" and unwritable, so the session must live under
/// the app-private data dir the shell exports as GETRIX_DATA_DIR.
fn session_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        let base = std::env::var_os("GETRIX_DATA_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join("torrent-session");
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    #[allow(unreachable_code)]
    PathBuf::from(".")
}
struct Runtime {
    handle: tokio::runtime::Handle,
    session: Arc<Session>,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Runtime {
    fn new(
        initial_peers: bool,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
        listen_port: u16,
        dht_enabled: bool,
        proxy: Option<String>,
    ) -> Result<Self, TorrentError> {
        let (tx, rx) = mpsc::sync_channel(1);
        let (stop, stop_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("getrix-torrent-runtime".into())
            .spawn(move || {
                let run = || -> Result<(), TorrentError> {
                    let rt = tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                        .map_err(fail)?;
                    // A SOCKS5 proxy carries peer TCP + HTTP(S)
                    // trackers. DHT (UDP), the incoming listener and
                    // UDP trackers (filtered in vendored librqbit
                    // when a proxy is set) would bypass it and leak
                    // the real IP, so they are off while proxied.
                    let proxied = proxy.is_some();
                    let options = SessionOptions {
                        connect: proxy.map(|proxy_url| ConnectionOptions {
                            proxy_url: Some(proxy_url),
                            enable_tcp: true,
                            peer_opts: None,
                        }),
                        dht: if initial_peers || !dht_enabled || proxied {
                            None
                        } else {
                            Some(librqbit::DhtSessionConfig {
                                persistence: None,
                                ..Default::default()
                            })
                        },
                        disable_local_service_discovery: true,
                        listen: if proxied {
                            None
                        } else {
                            Some(ListenerOptions {
                                listen_addr: if initial_peers {
                                    ([127, 0, 0, 1], 0).into()
                                } else {
                                    ([0, 0, 0, 0], listen_port).into()
                                },
                                ipv4_only: true,
                                ..Default::default()
                            })
                        },
                        ipv4_only: true,
                        getrix_download_budget: budget.clone(),
                        ..Default::default()
                    };
                    let session = rt
                        .block_on(Session::new_with_opts(session_dir(), options))
                        .map_err(fail)?;
                    tx.send(Ok((rt.handle().clone(), session.clone())))
                        .map_err(fail)?;
                    let _ = stop_rx.recv();
                    rt.block_on(session.stop());
                    Ok(())
                };
                if let Err(error) = run() {
                    let _ = tx.send(Err(error));
                }
            })
            .map_err(fail)?;
        let (handle, session) = rx.recv().map_err(fail)??;
        Ok(Self {
            handle,
            session,
            stop: Some(stop),
            thread: Some(thread),
        })
    }
    // Synchronous trait methods may be invoked from within another Tokio
    // runtime. Blocking on a scoped OS thread avoids nested-runtime panics.
    fn run<F: Future + Send>(&self, future: F) -> Result<F::Output, TorrentError>
    where
        F::Output: Send,
    {
        std::thread::scope(|s| s.spawn(|| self.handle.block_on(future)).join())
            .map_err(|_| fail("torrent runtime worker panicked"))
    }
    /// Like `run`, but the caller stops waiting after `timeout`
    /// (C20). The future must be `'static` (own its session/handle
    /// clones); on timeout it is detached, not cancelled, so callers
    /// must treat the operation outcome as unknown.
    fn run_timeout<F>(&self, future: F, timeout: Duration) -> Result<F::Output, TorrentError>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let handle = self.handle.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(handle.block_on(future));
        });
        rx.recv_timeout(timeout)
            .map_err(|_| fail("torrent operation timed out"))
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            // Bounded shutdown (C20): detach rather than hang Drop
            // forever on a wedged session stop.
            let (tx, rx) = mpsc::channel::<()>();
            std::thread::spawn(move || {
                let _ = t.join();
                let _ = tx.send(());
            });
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }
}
struct Entry {
    handle: Arc<ManagedTorrent>,
    layout: metainfo::Metainfo,
    hash: [u8; 20],
    factory: SafeFactory,
    priorities: Vec<FilePriority>,
    limits: TorrentLimits,
    cleanup_pending: bool,
    tracker_tiers: HashMap<String, u32>,
    last_reannounce: Option<Instant>,
    peer_samples: HashMap<SocketAddr, PeerSample>,
}
pub struct RqbitBackend {
    runtime: Runtime,
    /// Lazily created DHT-less session for magnet metadata
    /// resolution, so previewing a private magnet does not announce
    /// to the public DHT (C17).
    resolution_runtime: Mutex<Option<Arc<Runtime>>>,
    entries: Mutex<HashMap<String, Entry>>,
    operation: Mutex<()>,
    peers: Vec<SocketAddr>,
    /// SOCKS5 proxy for peer/tracker traffic, when configured.
    proxy: Option<String>,
    metadata_timeout: Duration,
    active_resolutions: AtomicUsize,
    /// Generation counter namespacing entry ids so a removed
    /// torrent's id can never address a later torrent (C21 ABA).
    next_generation: AtomicU64,
}
/// Blocking `Read + Seek` adapter over librqbit's async
/// [`librqbit::FileStream`], for the loopback HTTP stream endpoint
/// (thread-per-connection) and later the Android player bridge.
///
/// Each operation is spawned onto the torrent runtime and awaited
/// from the calling thread: `FileStream` reads use
/// `tokio::task::block_in_place` internally, which is only legal on
/// a runtime worker thread, so `Handle::block_on` on the stream
/// directly would panic. Spawning per operation keeps the stream on
/// workers while the caller stays a plain blocking thread. The
/// stream is moved into the task and back out, so at most one
/// operation is in flight per stream.
pub struct BlockingFileStream {
    len: u64,
    runtime: tokio::runtime::Handle,
    stream: Option<librqbit::FileStream>,
}

impl BlockingFileStream {
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn run_op<T, F>(&mut self, op: F) -> std::io::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(librqbit::FileStream) -> std::pin::Pin<
                Box<dyn Future<Output = (librqbit::FileStream, std::io::Result<T>)> + Send>,
            > + Send
            + 'static,
    {
        let stream = self
            .stream
            .take()
            .ok_or_else(|| std::io::Error::other("torrent stream is closed"))?;
        let task = self.runtime.spawn(op(stream));
        // Await the worker from this blocking thread. A scoped thread
        // avoids nested-runtime panics if the caller is itself async.
        let joined = std::thread::scope(|s| {
            s.spawn(|| self.runtime.block_on(task)).join()
        })
        .map_err(|_| std::io::Error::other("torrent stream worker panicked"))?;
        let (stream, result) =
            joined.map_err(|_| std::io::Error::other("torrent stream task failed"))?;
        self.stream = Some(stream);
        result
    }
}

impl std::io::Read for BlockingFileStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // Cap each engine read so one slow piece does not pin a huge
        // allocation; HTTP handlers use 64 KiB buffers anyway.
        let want = buf.len().min(1024 * 1024);
        let (n, data) = self.run_op(move |mut stream| {
            Box::pin(async move {
                use tokio::io::AsyncReadExt;
                let mut data = vec![0u8; want];
                let result = stream.read(&mut data).await.map(|n| (n, data));
                (stream, result)
            })
        })?;
        buf[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }
}

impl std::io::Seek for BlockingFileStream {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.run_op(move |mut stream| {
            Box::pin(async move {
                use tokio::io::AsyncSeekExt;
                let result = stream.seek(pos).await;
                (stream, result)
            })
        })
    }
}

impl RqbitBackend {
    pub fn new() -> Result<Self, TorrentError> {
        Self::with_initial_peers(Vec::new())
    }
    /// Explicit peers are useful for private swarms and loopback tests.
    pub fn with_initial_peers(peers: Vec<SocketAddr>) -> Result<Self, TorrentError> {
        Self::with_initial_peers_and_download_budget(peers, None)
    }
    /// Optional shared payload reservation, charged before peer requests.
    /// It does not cover tracker/metadata traffic or unsolicited payload.
    pub fn with_initial_peers_and_download_budget(
        peers: Vec<SocketAddr>,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
    ) -> Result<Self, TorrentError> {
        Self::with_network_options(peers, budget, 0, true)
    }
    /// Listening port and DHT are applied when the session is created.
    pub fn with_network_options(
        peers: Vec<SocketAddr>,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
        listen_port: u16,
        dht_enabled: bool,
    ) -> Result<Self, TorrentError> {
        Self::with_network_options_and_proxy(peers, budget, listen_port, dht_enabled, None)
    }

    /// Like [`Self::with_network_options`], with the global proxy
    /// setting applied. Torrent traffic can only use SOCKS5: an
    /// HTTP(S) proxy is rejected here (fail closed) rather than
    /// silently connecting directly. While proxied, DHT, the
    /// incoming listener and UDP trackers are disabled because they
    /// cannot go through the proxy and would leak the real IP.
    pub fn with_network_options_and_proxy(
        peers: Vec<SocketAddr>,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
        listen_port: u16,
        dht_enabled: bool,
        proxy: Option<String>,
    ) -> Result<Self, TorrentError> {
        let proxy = validate_torrent_proxy(proxy)?;
        if peers.len() > 128 {
            return Err(TorrentError::Rejected("too many initial peers".into()));
        }
        if peers.iter().any(|p| p.port() == 0) {
            return Err(TorrentError::Rejected("invalid peer port".into()));
        }
        let local_only = !peers.is_empty() && peers.iter().all(|peer| peer.ip().is_loopback());
        Ok(Self {
            runtime: Runtime::new(local_only, budget, listen_port, dht_enabled, proxy.clone())?,
            resolution_runtime: Mutex::new(None),
            entries: Mutex::new(HashMap::new()),
            operation: Mutex::new(()),
            peers,
            proxy,
            metadata_timeout: Duration::from_secs(60),
            active_resolutions: AtomicUsize::new(0),
            next_generation: AtomicU64::new(0),
        })
    }
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.runtime.session.listen_addr()
    }

    /// Open a seekable, blocking reader over one file of a managed
    /// torrent for play-before-download streaming.
    ///
    /// Reads block until the piece covering the read position has
    /// been downloaded and hash-verified; they never return
    /// unverified or zero-filled bytes for missing pieces. While the
    /// stream is open, librqbit prioritizes the pieces ahead of the
    /// read position (and re-prioritizes on seek), so the caller
    /// should also resume the torrent, raise the file's priority and
    /// enable sequential mode — opening a stream on a paused torrent
    /// only serves pieces that are already present. The caller owns
    /// that policy (including persisting it); this is the mechanism.
    pub fn open_file_stream(
        &self,
        id: &str,
        file_index: usize,
    ) -> Result<BlockingFileStream, TorrentError> {
        let handle = self.handle(id)?;
        // Validate the index against Getrix's own layout before
        // handing it to the engine.
        {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let entry = entries
                .get(id)
                .ok_or_else(|| TorrentError::NotFound(id.into()))?;
            ensure_active(entry)?;
            if file_index >= entry.layout.files.len() {
                return Err(TorrentError::Rejected("invalid file index".into()));
            }
        }
        // stream() waits out the initial piece check; bound the wait
        // so a wedged check cannot hang the HTTP handler forever.
        let stream = self
            .runtime
            .run_timeout(
                async move { handle.stream(file_index).await },
                Duration::from_secs(120),
            )?
            .map_err(fail)?;
        Ok(BlockingFileStream {
            len: stream.len(),
            runtime: self.runtime.handle.clone(),
            stream: Some(stream),
        })
    }
    /// Pause independent jobs concurrently in bounded batches, while excluding
    /// all other backend operations. Results retain input order. A failed stop
    /// is reported individually; callers must not persist it as paused.
    pub fn pause_many(
        &self,
        ids: &[String],
    ) -> Result<Vec<Result<(), TorrentError>>, TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let mut unique = HashSet::new();
        if ids.iter().any(|id| !unique.insert(id)) {
            return Err(TorrentError::Rejected(
                "duplicate torrent in pause batch".into(),
            ));
        }
        let mut results = Vec::with_capacity(ids.len());
        for batch in ids.chunks(32) {
            let handles: Vec<_> = batch.iter().map(|id| self.handle(id)).collect();
            let session = self.runtime.session.clone();
            let outcomes = self.runtime.run_timeout(
                async move {
                    let mut tasks = tokio::task::JoinSet::new();
                    for (index, handle) in handles.into_iter().enumerate() {
                        let session = session.clone();
                        tasks.spawn(async move {
                            let result = match handle {
                                Err(error) => Err(error),
                                Ok(handle)
                                    if matches!(
                                        handle.stats().state,
                                        TorrentStatsState::Paused
                                    ) =>
                                {
                                    Ok(())
                                }
                                Ok(handle) => session.pause(&handle).await.map_err(fail),
                            };
                            (index, result)
                        });
                    }
                    let mut outcomes = vec![Err(fail("pause task failed")); tasks.len()];
                    while let Some(result) = tasks.join_next().await {
                        if let Ok((index, result)) = result {
                            outcomes[index] = result;
                        }
                    }
                    outcomes
                },
                Duration::from_secs(120),
            )?;
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            for (id, result) in batch.iter().zip(outcomes.iter()) {
                if result.is_ok() {
                    if let Some(entry) = entries.get_mut(id) {
                        entry.peer_samples.clear();
                    }
                }
            }
            results.extend(outcomes);
        }
        Ok(results)
    }
    /// Add selected files with the sequential preference in force before any
    /// piece requests. High-priority files are still scheduled before Normal.
    pub fn add_resolved_selected_sequential(
        &self,
        resolved: ResolvedTorrent,
        options: AddOptions,
        priorities: &[FilePriority],
        sequential: bool,
    ) -> Result<String, TorrentError> {
        self.add_resolved_selected_with_budget(resolved, options, priorities, sequential, None)
    }
    /// Install selection, sequential mode and a shared queue budget before
    /// any peer requests, including when the job starts immediately.
    pub fn add_resolved_selected_with_budget(
        &self,
        resolved: ResolvedTorrent,
        options: AddOptions,
        priorities: &[FilePriority],
        sequential: bool,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
    ) -> Result<String, TorrentError> {
        self.add_resolved_configured(
            resolved,
            options,
            priorities,
            TorrentLimits::default(),
            sequential,
            budget,
        )
    }
    /// Install all initial transfer controls before peer requests begin.
    pub fn add_resolved_configured(
        &self,
        resolved: ResolvedTorrent,
        options: AddOptions,
        priorities: &[FilePriority],
        limits: TorrentLimits,
        sequential: bool,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
    ) -> Result<String, TorrentError> {
        self.add_resolved_inner(
            resolved,
            options,
            false,
            Some(priorities),
            limits,
            sequential,
            budget,
        )
    }
    /// Set an additional shared download budget on a fully paused torrent.
    /// Use a shared budget for all torrents and direct jobs in the same queue.
    /// Rate changes on the budget itself remain effective while running.
    pub fn set_download_budget_paused(
        &self,
        id: &str,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
    ) -> Result<(), TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let handle = self.handle(id)?;
        if !matches!(handle.stats().state, TorrentStatsState::Paused) {
            return Err(TorrentError::Rejected(
                "torrent must be fully paused to change shared budget".into(),
            ));
        }
        handle.set_getrix_download_budget(budget);
        Ok(())
    }
    /// Read the current in-memory request scheduling preference.
    pub fn sequential(&self, id: &str) -> Result<bool, TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.handle(id)?.getrix_sequential())
    }
    /// Read the currently installed per-torrent payload limits.
    pub fn torrent_limits(&self, id: &str) -> Result<TorrentLimits, TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(entry)?;
        Ok(entry.limits)
    }
    /// Caller must only use resume for a previously recorded job.
    pub fn restore(&self, raw: Vec<u8>, options: AddOptions) -> Result<String, TorrentError> {
        self.add_inner(TorrentSource::Metainfo(raw), options, true)
    }
    /// Restore a recorded job with its file selection and limits installed
    /// before peer requests. The caller owns durable records and must provide
    /// the exact validated metainfo and the previously recorded job folder.
    /// Additional magnet-only tracker URLs are not restored by this method.
    pub fn restore_selected(
        &self,
        raw: Vec<u8>,
        options: AddOptions,
        priorities: &[FilePriority],
        limits: TorrentLimits,
    ) -> Result<String, TorrentError> {
        self.restore_selected_with_trackers(raw, &[], options, priorities, limits)
    }
    /// Restore only if the exact info dictionary matches a previously recorded
    /// hash. Mismatch is rejected before the saved folder is opened.
    pub fn restore_verified(
        &self,
        raw: Vec<u8>,
        expected_infohash: [u8; 20],
        magnet_trackers: &[String],
        options: AddOptions,
        priorities: &[FilePriority],
        limits: TorrentLimits,
    ) -> Result<String, TorrentError> {
        self.restore_verified_sequential(
            raw,
            expected_infohash,
            magnet_trackers,
            options,
            priorities,
            false,
            limits,
        )
    }
    /// Restore with the recorded scheduling preference before any requests.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_verified_sequential(
        &self,
        raw: Vec<u8>,
        expected_infohash: [u8; 20],
        magnet_trackers: &[String],
        options: AddOptions,
        priorities: &[FilePriority],
        sequential: bool,
        limits: TorrentLimits,
    ) -> Result<String, TorrentError> {
        self.restore_verified_with_budget(
            raw,
            expected_infohash,
            magnet_trackers,
            options,
            priorities,
            sequential,
            limits,
            None,
        )
    }
    /// Restore validated metadata with all scheduling controls installed before start.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_verified_with_budget(
        &self,
        raw: Vec<u8>,
        expected_infohash: [u8; 20],
        magnet_trackers: &[String],
        options: AddOptions,
        priorities: &[FilePriority],
        sequential: bool,
        limits: TorrentLimits,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
    ) -> Result<String, TorrentError> {
        let (_, actual) = metainfo::validate_with_infohash(&raw)?;
        if actual != expected_infohash {
            return Err(TorrentError::Rejected(
                "stored torrent infohash mismatch".into(),
            ));
        }
        to_rate(limits)?;
        let trackers = validated_extra_trackers(magnet_trackers)?;
        let mut resolved = self.resolve_source(TorrentSource::Metainfo(raw))?;
        resolved.trackers = trackers;
        self.add_resolved_inner(
            resolved,
            options,
            true,
            Some(priorities),
            limits,
            sequential,
            budget,
        )
    }
    /// As `restore_selected`, additionally restore validated magnet tracker
    /// URLs supplied by the caller's record. No peer addresses are persisted.
    pub fn restore_selected_with_trackers(
        &self,
        raw: Vec<u8>,
        magnet_trackers: &[String],
        options: AddOptions,
        priorities: &[FilePriority],
        limits: TorrentLimits,
    ) -> Result<String, TorrentError> {
        // Validate all external record fields before touching saved files.
        to_rate(limits)?;
        let trackers = validated_extra_trackers(magnet_trackers)?;
        let mut resolved = self.resolve_source(TorrentSource::Metainfo(raw))?;
        resolved.trackers = trackers;
        self.add_resolved_inner(
            resolved,
            options,
            true,
            Some(priorities),
            limits,
            false,
            None,
        )
    }
    fn add_inner(
        &self,
        source: TorrentSource,
        options: AddOptions,
        resume: bool,
    ) -> Result<String, TorrentError> {
        let resolved = self.resolve_source(source)?;
        self.add_resolved_inner(
            resolved,
            options,
            resume,
            None,
            TorrentLimits::default(),
            false,
            None,
        )
    }
    fn resolution_runtime(&self) -> Result<Arc<Runtime>, TorrentError> {
        let mut slot = self
            .resolution_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(runtime) = slot.as_ref() {
            return Ok(runtime.clone());
        }
        // Loopback-only listener, DHT off: metadata discovery can
        // only contact the (single) tracker in the sanitized magnet
        // plus explicitly configured initial peers (C17).
        let runtime = Arc::new(Runtime::new(true, None, 0, false, self.proxy.clone())?);
        *slot = Some(runtime.clone());
        Ok(runtime)
    }
    fn resolve_source(&self, source: TorrentSource) -> Result<ResolvedTorrent, TorrentError> {
        // Network discovery may take a long time. Do not hold the operation
        // mutex: existing jobs must remain controllable while metadata resolves.
        let (raw, trackers, discovered_peers) = match source {
            TorrentSource::Metainfo(bytes) => (bytes, Vec::new(), Vec::new()),
            TorrentSource::Magnet(uri) => {
                let _permit = ResolutionPermit::acquire(&self.active_resolutions)?;
                let expected = crate::magnet::v1_infohash(&uri)?;
                let trackers = magnet_trackers(&uri)?;
                // Resolve through the DHT-less session with a
                // sanitized magnet carrying only the infohash and the
                // first tracker (C17/C26): the private bit is unknown
                // until metadata arrives, so discovery must not
                // announce to DHT or every tracker, and `so=`/other
                // parameters cannot influence selection.
                let sanitized = sanitized_magnet(&expected, trackers.first());
                let runtime = self.resolution_runtime()?;
                let session = runtime.session.clone();
                let peers = self.peers.clone();
                let timeout = self.metadata_timeout;
                let result = runtime
                    .run(async move {
                        tokio::time::timeout(
                            timeout,
                            session.add_torrent(
                                AddTorrent::from_url(sanitized.as_str()),
                                Some(AddTorrentOptions {
                                    list_only: true,
                                    initial_peers: Some(peers),
                                    ..Default::default()
                                }),
                            ),
                        )
                        .await
                    })?
                    .map_err(|_| fail("magnet metadata timed out"))?
                    .map_err(fail)?;
                let (raw, discovered_peers) = match result {
                    AddTorrentResponse::ListOnly(v) => {
                        // Discovery can use DHT or multiple trackers before
                        // the private bit is known. Do not carry those peers
                        // into the private payload session.
                        let peers = if v.info.info().private {
                            Vec::new()
                        } else {
                            // Discovered peers get a public-IP policy
                            // (C18); explicit initial peers are the
                            // caller's documented opt-in.
                            v.seen_peers
                                .into_iter()
                                .filter(|peer| public_ip(peer.ip()) && peer.port() != 0)
                                .take(128)
                                .collect()
                        };
                        (v.torrent_bytes.to_vec(), peers)
                    }
                    _ => return Err(fail("unexpected magnet resolution response")),
                };
                let (_, actual) = metainfo::validate_with_infohash(&raw)?;
                if actual != expected {
                    return Err(TorrentError::Rejected("magnet hash mismatch".into()));
                }
                (raw, trackers, discovered_peers)
            }
        };
        let (layout, hash) = metainfo::validate_with_infohash(&raw)?;
        let tiers = tracker_tiers(&raw)?;
        validate_combined_trackers(&tiers, &trackers)?;
        let metadata = TorrentMetadata {
            name: layout.name.clone(),
            infohash_v1: hash,
            total_size: layout.total_size,
            piece_length: layout.piece_length,
            files: layout
                .files
                .iter()
                .enumerate()
                .map(|(index, file)| TorrentFile {
                    index,
                    path: file.path.clone(),
                    length: file.length,
                    downloaded: 0,
                    priority: FilePriority::Normal,
                })
                .collect(),
        };
        Ok(ResolvedTorrent {
            metainfo: raw,
            trackers,
            peers: discovered_peers,
            metadata,
        })
    }
    #[allow(clippy::too_many_arguments)]
    fn add_resolved_inner(
        &self,
        resolved: ResolvedTorrent,
        options: AddOptions,
        resume: bool,
        initial_priorities: Option<&[FilePriority]>,
        limits: TorrentLimits,
        sequential: bool,
        budget: Option<Arc<dyn GetrixDownloadBudget>>,
    ) -> Result<String, TorrentError> {
        let ratelimits = to_rate(limits)?;
        let ResolvedTorrent {
            metainfo: raw,
            trackers,
            peers: discovered_peers,
            metadata: _,
        } = resolved;
        let (layout, hash) = metainfo::validate_with_infohash(&raw)?;
        let tracker_tiers = tracker_tiers(&raw)?;
        validate_combined_trackers(&tracker_tiers, &trackers)?;
        let priorities = match initial_priorities {
            // All-Skip is allowed for a paused (metadata-only) add
            // (C26); a running torrent needs at least one file.
            Some(p)
                if p.len() == layout.files.len()
                    && (options.paused || p.iter().any(|p| *p != FilePriority::Skip)) =>
            {
                p.to_vec()
            }
            Some(_) => return Err(TorrentError::Rejected("invalid file selection".into())),
            None => vec![FilePriority::Normal; layout.files.len()],
        };
        let selected = priorities
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (*p != FilePriority::Skip).then_some(i))
            .collect::<Vec<_>>();
        let order = file_order(&priorities);
        let selected = initial_priorities.map(|_| selected);
        let order = initial_priorities.map(|_| order);
        // Serialize the duplicate check, fresh-directory creation and insert.
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        if self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|e| e.hash == hash)
        {
            return Err(TorrentError::Rejected("already managed".into()));
        }
        // Prepare only selected files (C19); skipped files are
        // created lazily if a boundary piece needs them.
        let selected_flags: Vec<bool> = priorities
            .iter()
            .map(|p| *p != FilePriority::Skip)
            .collect();
        let factory = SafeFactory::new(SafeFiles::open_selected(
            &options.save_path,
            layout.clone(),
            resume,
            &selected_flags,
        )?);
        // Magnet trackers already in the metainfo are not passed
        // again: the engine merges rather than dedupes, and private
        // trackers treat duplicate announces as abuse (C17/C25).
        let extra_trackers: Vec<String> = trackers
            .iter()
            .filter(|tracker| !tracker_tiers.contains_key(*tracker))
            .cloned()
            .collect();
        let session = self.runtime.session.clone();
        let initial_peers = combined_peers(&self.peers, &discovered_peers);
        let factory_for_add = factory.clone();
        let added = self.runtime.run(async move {
            session
                .add_torrent(
                    AddTorrent::from_bytes(raw.clone()),
                    Some(AddTorrentOptions {
                        paused: options.paused,
                        only_files: selected,
                        getrix_file_order: order,
                        getrix_sequential: sequential,
                        getrix_download_budget: budget,
                        overwrite: true,
                        ratelimits,
                        initial_peers: Some(initial_peers),
                        trackers: Some(extra_trackers),
                        storage_factory: Some(factory_for_add.boxed()),
                        ..Default::default()
                    }),
                )
                .await
        });
        // On any add failure, remove the just-created tree (fresh
        // adds only) so a retry is not wedged by the orphan, and
        // evict an AlreadyManaged session entry we do not own (C21).
        let cleanup_fresh = |factory: &SafeFactory| {
            if !resume {
                let _ = factory.files().remove_known_files();
            }
        };
        let added = match added {
            Ok(Ok(response)) => response,
            Ok(Err(e)) => {
                cleanup_fresh(&factory);
                return Err(fail(e));
            }
            Err(e) => {
                cleanup_fresh(&factory);
                return Err(e);
            }
        };
        let handle = match added {
            AddTorrentResponse::Added(_, h) => h,
            AddTorrentResponse::AlreadyManaged(engine_id, _) => {
                let session = self.runtime.session.clone();
                let _ = self.runtime.run_timeout(
                    async move {
                        session
                            .delete(librqbit::api::TorrentIdOrHash::Id(engine_id), false)
                            .await
                    },
                    Duration::from_secs(30),
                );
                cleanup_fresh(&factory);
                return Err(TorrentError::Rejected(
                    "torrent was already managed by the engine; retry".into(),
                ));
            }
            _ => {
                cleanup_fresh(&factory);
                return Err(fail("unexpected add response"));
            }
        };
        // Namespace the engine id with a generation (C21 ABA).
        let generation = self.next_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("{}-{generation}", handle.id());
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id.clone(),
                Entry {
                    handle,
                    layout,
                    hash,
                    factory,
                    priorities,
                    limits,
                    cleanup_pending: false,
                    tracker_tiers,
                    last_reannounce: None,
                    peer_samples: HashMap::new(),
                },
            );
        Ok(id)
    }
    fn handle(&self, id: &str) -> Result<Arc<ManagedTorrent>, TorrentError> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let e = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(e)?;
        Ok(e.handle.clone())
    }
}
// Rates are interval averages of payload byte counters, not estimates based
// on connection age. First observation and counter resets have unknown rates.
struct PeerSample {
    at: Instant,
    downloaded: u64,
    uploaded: u64,
}
fn peer_rates(
    previous: &mut PeerSample,
    now: Instant,
    downloaded: u64,
    uploaded: u64,
) -> (Option<u64>, Option<u64>) {
    let elapsed = now.saturating_duration_since(previous.at);
    if downloaded < previous.downloaded || uploaded < previous.uploaded {
        *previous = PeerSample {
            at: now,
            downloaded,
            uploaded,
        };
        return (None, None);
    }
    // Avoid unstable numbers and retain the longer baseline if polled rapidly.
    if elapsed < Duration::from_millis(200) {
        return (None, None);
    }
    let rate = |diff: u64| -> u64 {
        let bytes = u128::from(diff) * 1_000_000_000 / elapsed.as_nanos();
        bytes.min(u128::from(u64::MAX)) as u64
    };
    let result = (
        Some(rate(downloaded - previous.downloaded)),
        Some(rate(uploaded - previous.uploaded)),
    );
    *previous = PeerSample {
        at: now,
        downloaded,
        uploaded,
    };
    result
}
fn ensure_active(entry: &Entry) -> Result<(), TorrentError> {
    if entry.cleanup_pending {
        return Err(TorrentError::Unavailable(
            "torrent stopped; file cleanup is pending".into(),
        ));
    }
    Ok(())
}
// Bound concurrent BEP 9 work across callers; the guard also releases on
// validation errors, timeout, or unwind.
struct ResolutionPermit<'a>(&'a AtomicUsize);
impl<'a> ResolutionPermit<'a> {
    fn acquire(active: &'a AtomicUsize) -> Result<Self, TorrentError> {
        let mut current = active.load(Ordering::Acquire);
        loop {
            if current >= 4 {
                return Err(TorrentError::Unavailable(
                    "too many concurrent magnet resolutions".into(),
                ));
            }
            match active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        Ok(Self(active))
    }
}
impl Drop for ResolutionPermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Conservative public-unicast policy for tracker/peer addresses
/// (C18), mirroring dm-grabber's `public_ip` (not a dependency here).
pub(crate) fn public_ip(addr: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match addr {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(x == 0
                || x == 10
                || x == 127
                || x >= 224
                || (x == 100 && (64..=127).contains(&y))
                || (x == 169 && y == 254)
                || (x == 172 && (16..=31).contains(&y))
                || (x == 192 && y == 168)
                || (x == 192 && y == 0 && (z == 0 || z == 2))
                || (x == 192 && y == 88 && z == 99)
                || (x == 198 && (y == 18 || y == 19))
                || (x == 198 && y == 51 && z == 100)
                || (x == 203 && y == 0 && z == 113))
        }
        IpAddr::V6(a) => {
            let seg = a.segments();
            (seg[0] & 0xe000) == 0x2000
                && !(seg[0] == 0x2001 && seg[1] < 0x0200)
                && !(seg[0] == 0x2001 && seg[1] == 0x0db8)
                && seg[0] != 0x2002
                && !(seg[0] == 0x3fff && (seg[1] & 0xf000) == 0)
                && !((seg[4] == 0 || seg[4] == 0x0200) && seg[5] == 0x5efe)
        }
    }
}

/// Magnet containing only the validated infohash and (optionally)
/// the first tracker, rebuilt from validated parts (C17/C26).
fn sanitized_magnet(infohash: &[u8; 20], first_tracker: Option<&String>) -> String {
    let hex: String = infohash.iter().map(|b| format!("{b:02x}")).collect();
    let mut magnet = format!("magnet:?xt=urn:btih:{hex}");
    if let Some(tracker) = first_tracker {
        // Percent-encode everything outside the unreserved set.
        let mut encoded = String::new();
        for byte in tracker.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                encoded.push(byte as char);
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
        magnet.push_str("&tr=");
        magnet.push_str(&encoded);
    }
    magnet
}

/// Tracker URL safe for API/UI output (C34): userinfo and fragment
/// stripped, passkey-like query values masked. Path passkeys
/// (`/announce/<passkey>`) cannot be distinguished from ordinary
/// paths and are left; query/userinfo secrets are the common shape.
fn redact_tracker_url(url: &url::Url) -> String {
    let mut url = url.clone();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    if let Some(query) = url.query().map(str::to_owned) {
        let redacted: Vec<String> = query
            .split('&')
            .map(|pair| {
                let (key, _) = pair.split_once('=').unwrap_or((pair, ""));
                let lower = key.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "passkey"
                        | "key"
                        | "token"
                        | "auth"
                        | "password"
                        | "secret"
                        | "apikey"
                        | "api_key"
                        | "access_token"
                ) {
                    format!("{key}=[redacted]")
                } else {
                    pair.to_string()
                }
            })
            .collect();
        url.set_query(Some(&redacted.join("&")));
    }
    url.to_string()
}

/// Redact URLs embedded in an engine error string (C34).
fn redact_error_text(text: &str) -> String {
    text.split_whitespace()
        .map(|token| {
            let trimmed = token.trim_matches(|c| matches!(c, '"' | '\'' | '(' | ')' | ','));
            if trimmed.contains("://") {
                if let Ok(url) = url::Url::parse(trimmed) {
                    return redact_tracker_url(&url);
                }
            }
            token.to_string()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn validate_tracker_url(url: &url::Url) -> Result<(), TorrentError> {
    if !matches!(url.scheme(), "http" | "https" | "udp")
        || url.host_str().is_none()
        || url.fragment().is_some()
        || url.port_or_known_default().is_none_or(|port| port == 0)
    {
        return Err(TorrentError::Rejected(
            "unsupported tracker URL or port".into(),
        ));
    }
    // Address policy (C18): torrent files/magnets must not aim
    // tracker requests at loopback/LAN services. Hostnames are
    // resolved by the engine, so this covers IP literals and
    // localhost names; DNS-level pinning is not available here.
    // Note: `url` only parses IP hosts for special schemes, so a
    // `udp://192.168.1.1` host arrives as a domain string; check the
    // literal form too.
    if let Some(host) = url.host_str() {
        if let Ok(ip) = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
        {
            if !public_ip(ip) {
                return Err(TorrentError::Rejected(
                    "tracker host is not a public address".into(),
                ));
            }
        }
    }
    match url.host() {
        Some(url::Host::Ipv4(a)) if !public_ip(std::net::IpAddr::V4(a)) => {
            return Err(TorrentError::Rejected(
                "tracker host is not a public address".into(),
            ));
        }
        Some(url::Host::Ipv6(a)) if !public_ip(std::net::IpAddr::V6(a)) => {
            return Err(TorrentError::Rejected(
                "tracker host is not a public address".into(),
            ));
        }
        Some(url::Host::Domain(name)) => {
            let lower = name.trim_end_matches('.').to_ascii_lowercase();
            if lower == "localhost" || lower.ends_with(".localhost") {
                return Err(TorrentError::Rejected(
                    "tracker host is not a public address".into(),
                ));
            }
        }
        _ => {}
    }
    // BEP 41 URLData is sent in one bounded UDP datagram; reject rather
    // than truncate a passkey or silently accept a tracker we cannot use.
    if url.scheme() == "udp"
        && url
            .path()
            .len()
            .saturating_add(url.query().map_or(0, |q| q.len() + 1))
            > 16 * 1024
    {
        return Err(TorrentError::Rejected(
            "UDP tracker URL data exceeds limit".into(),
        ));
    }
    Ok(())
}

fn validated_extra_trackers(trackers: &[String]) -> Result<Vec<String>, TorrentError> {
    if trackers.len() > 64 {
        return Err(TorrentError::Rejected("too many magnet trackers".into()));
    }
    let total = trackers
        .iter()
        .try_fold(0usize, |total, tracker| total.checked_add(tracker.len()));
    if total.is_none_or(|total| total > 64 * 1024) {
        return Err(TorrentError::Rejected(
            "magnet trackers exceed length limit".into(),
        ));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for value in trackers {
        let tracker = url::Url::parse(value).map_err(fail)?;
        validate_tracker_url(&tracker)?;
        let normalized = tracker.to_string();
        if seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }
    Ok(out)
}
// Bound the effective union, not just each independent input: metainfo and
// magnet/manual trackers are merged by the engine. Validate before storage.
fn validate_combined_trackers(
    base: &HashMap<String, u32>,
    additional: &[String],
) -> Result<(), TorrentError> {
    let mut urls: HashSet<String> = base.keys().cloned().collect();
    urls.extend(validated_extra_trackers(additional)?);
    if urls.len() > 64 || urls.iter().map(String::len).sum::<usize>() > 65536 {
        return Err(TorrentError::Rejected("tracker limit exceeded".into()));
    }
    Ok(())
}

/// Validate and normalize a tracker addition against a stored metainfo and
/// additional tracker list, without opening storage or contacting the network.
pub fn validate_tracker_addition(
    metainfo: &[u8],
    additional: &[String],
    value: &str,
) -> Result<String, TorrentError> {
    let base = tracker_tiers(metainfo)?;
    let extras = validated_extra_trackers(additional)?;
    let tracker = validated_extra_trackers(&[value.to_owned()])?
        .pop()
        .ok_or_else(|| TorrentError::Rejected("tracker is invalid".into()))?;
    let mut all: HashSet<String> = base.into_keys().collect();
    all.extend(extras);
    if all.contains(&tracker) {
        return Err(TorrentError::Rejected("tracker already exists".into()));
    }
    if all.len() >= 64
        || all
            .iter()
            .map(String::len)
            .sum::<usize>()
            .saturating_add(tracker.len())
            > 65536
    {
        return Err(TorrentError::Rejected("tracker limit exceeded".into()));
    }
    Ok(tracker)
}

/// Prepare a restart record with a tracker removed from both the metainfo
/// envelope and additional list. The original info dictionary (and therefore
/// infohash) is retained byte-for-byte. This does not mutate the engine.
pub fn prepare_tracker_removal(
    metainfo: &[u8],
    additional: &[String],
    value: &str,
) -> Result<(String, Vec<u8>, Vec<String>), TorrentError> {
    use crate::security::Value;
    let (_, original_hash) = metainfo::validate_with_infohash(metainfo)?;
    let base = tracker_tiers(metainfo)?;
    let normalized = validated_extra_trackers(additional)?;
    let tracker = validated_extra_trackers(&[value.to_owned()])?
        .pop()
        .ok_or_else(|| TorrentError::Rejected("tracker is invalid".into()))?;
    if !base.contains_key(&tracker) && !normalized.contains(&tracker) {
        return Err(TorrentError::Rejected("tracker not found".into()));
    }
    let retained: Vec<String> = additional
        .iter()
        .zip(normalized)
        .filter_map(|(raw, parsed)| (parsed != tracker).then_some(raw.clone()))
        .collect();
    if !base.contains_key(&tracker) {
        return Ok((tracker, metainfo.to_vec(), retained));
    }
    let (root, info) = crate::security::parse_bencode_with_info(metainfo)?;
    let Value::Dict(mut fields) = root else {
        return Err(TorrentError::Rejected(
            "metainfo must be a dictionary".into(),
        ));
    };
    let is_target = |v: &Value<'_>| -> bool {
        match v {
            Value::Bytes(bytes) => std::str::from_utf8(bytes)
                .ok()
                .and_then(|s| url::Url::parse(s).ok())
                .is_some_and(|url| url.as_str() == tracker),
            _ => false,
        }
    };
    let mut list_had_entries = false;
    let mut list_has_entries = false;
    for (key, value) in &mut fields {
        if *key == b"announce-list" {
            let Value::List(tiers) = value else {
                unreachable!("tracker_tiers checked type")
            };
            for tier in tiers {
                let Value::List(items) = tier else {
                    unreachable!("tracker_tiers checked type")
                };
                list_had_entries |= !items.is_empty();
                items.retain(|item| !is_target(item));
                list_has_entries |= !items.is_empty();
            }
        }
    }
    // If removing the last list entry, do not silently enable an unrelated
    // fallback primary URL which the engine previously ignored.
    fields.retain(|(key, value)| {
        *key != b"announce" || !(is_target(value) || list_had_entries && !list_has_entries)
    });
    fn bytes(out: &mut Vec<u8>, value: &[u8]) {
        out.extend_from_slice(value.len().to_string().as_bytes());
        out.push(b':');
        out.extend_from_slice(value);
    }
    fn encode(out: &mut Vec<u8>, value: &Value<'_>) {
        match value {
            Value::Integer(n) => {
                out.push(b'i');
                out.extend_from_slice(n.to_string().as_bytes());
                out.push(b'e');
            }
            Value::Bytes(data) => bytes(out, data),
            Value::List(items) => {
                out.push(b'l');
                for item in items {
                    encode(out, item);
                }
                out.push(b'e');
            }
            Value::Dict(items) => {
                out.push(b'd');
                for (key, item) in items {
                    bytes(out, key);
                    encode(out, item);
                }
                out.push(b'e');
            }
        }
    }
    let mut edited = Vec::with_capacity(metainfo.len());
    edited.push(b'd');
    for (key, value) in fields {
        bytes(&mut edited, key);
        if key == b"info" {
            edited.extend_from_slice(info);
        } else {
            encode(&mut edited, &value);
        }
    }
    edited.push(b'e');
    let (_, edited_hash) = metainfo::validate_with_infohash(&edited)?;
    let remaining = tracker_tiers(&edited)?;
    let mut expected = base;
    expected.remove(&tracker);
    if edited_hash != original_hash || remaining != expected {
        return Err(TorrentError::Rejected(
            "tracker removal changed torrent identity or other trackers".into(),
        ));
    }
    Ok((tracker, edited, retained))
}

fn magnet_trackers(uri: &str) -> Result<Vec<String>, TorrentError> {
    let parsed = url::Url::parse(uri).map_err(fail)?;
    // Limit before collecting potentially attacker-controlled query strings.
    let mut trackers = Vec::new();
    for (_, value) in parsed.query_pairs().filter(|(name, _)| name == "tr") {
        if trackers.len() >= 64 {
            return Err(TorrentError::Rejected("too many magnet trackers".into()));
        }
        trackers.push(value.into_owned());
    }
    validated_extra_trackers(&trackers)
}
// Match librqbit's BEP 12 preference: use an announce-list containing
// at least one entry (even an empty string) in preference to announce. Reject malformed/excessive declarations before the
// engine starts tracker tasks; the engine currently does not enforce tiers.
fn tracker_tiers(raw: &[u8]) -> Result<HashMap<String, u32>, TorrentError> {
    use crate::security::Value;
    fn url_of(value: &Value<'_>) -> Result<Option<String>, TorrentError> {
        let Value::Bytes(value) = value else {
            return Err(TorrentError::Rejected("invalid tracker URL field".into()));
        };
        if value.is_empty() {
            return Ok(None);
        }
        let value = std::str::from_utf8(value)
            .map_err(|_| TorrentError::Rejected("tracker URL is not UTF-8".into()))?;
        let url = url::Url::parse(value)
            .map_err(|_| TorrentError::Rejected("invalid tracker URL".into()))?;
        validate_tracker_url(&url)?;
        Ok(Some(url.to_string()))
    }
    let Value::Dict(root) = crate::security::parse_bencode(raw)? else {
        return Err(TorrentError::Rejected(
            "metainfo must be a dictionary".into(),
        ));
    };
    let mut primary = None;
    let mut primary_error = None;
    let mut list = Vec::new();
    let mut list_has_entries = false;
    for (key, value) in &root {
        match *key {
            // A malformed `announce` is only fatal when there is no
            // usable announce-list (C25), matching BEP 12 preference.
            b"announce" => match url_of(value) {
                Ok(url) => primary = url,
                Err(e) => primary_error = Some(e),
            },
            b"announce-list" => {
                let Value::List(tiers) = value else {
                    return Err(TorrentError::Rejected("invalid tracker tiers".into()));
                };
                let mut count = 0usize;
                for (tier, group) in tiers.iter().enumerate() {
                    let Value::List(group) = group else {
                        return Err(TorrentError::Rejected("invalid tracker tier".into()));
                    };
                    for tracker in group {
                        list_has_entries = true;
                        count += 1;
                        if count > 64 {
                            return Err(TorrentError::Rejected("too many trackers".into()));
                        }
                        if let Some(url) = url_of(tracker)? {
                            list.push((url, tier as u32));
                        }
                    }
                }
            }
            _ => (),
        }
    }
    if !list_has_entries {
        if let Some(error) = primary_error {
            return Err(error);
        }
        if let Some(url) = primary {
            list.push((url, 0));
        }
    }
    let mut result = HashMap::new();
    for (url, tier) in list {
        result.entry(url).or_insert(tier);
    }
    Ok(result)
}
fn combined_peers(initial: &[SocketAddr], found: &[SocketAddr]) -> Vec<SocketAddr> {
    initial
        .iter()
        .chain(found)
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .take(128)
        .collect()
}
fn file_order(priorities: &[FilePriority]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..priorities.len()).collect();
    order.sort_by_key(|&i| match priorities[i] {
        FilePriority::High => 0,
        FilePriority::Normal => 1,
        FilePriority::Skip => 2,
    });
    order
}
fn to_rate(limits: TorrentLimits) -> Result<librqbit::limits::LimitsConfig, TorrentError> {
    fn convert(n: u64) -> Result<Option<NonZeroU32>, TorrentError> {
        // governor's per-second quota has nanosecond precision; larger
        // values would round the replenish interval down to zero, so
        // clamp to the maximum representable rate instead of
        // rejecting (C26) — effectively unlimited.
        Ok(NonZeroU32::new(
            u32::try_from(n.min(1_000_000_000)).map_err(fail)?,
        ))
    }
    Ok(librqbit::limits::LimitsConfig {
        download_bps: convert(limits.download_bps)?,
        upload_bps: convert(limits.upload_bps)?,
    })
}
impl TorrentBackend for RqbitBackend {
    fn resolve(&self, source: TorrentSource) -> Result<ResolvedTorrent, TorrentError> {
        self.resolve_source(source)
    }
    fn add_resolved(
        &self,
        resolved: ResolvedTorrent,
        options: AddOptions,
    ) -> Result<String, TorrentError> {
        self.add_resolved_inner(
            resolved,
            options,
            false,
            None,
            TorrentLimits::default(),
            false,
            None,
        )
    }
    fn add_resolved_selected(
        &self,
        resolved: ResolvedTorrent,
        options: AddOptions,
        priorities: &[FilePriority],
    ) -> Result<String, TorrentError> {
        self.add_resolved_inner(
            resolved,
            options,
            false,
            Some(priorities),
            TorrentLimits::default(),
            false,
            None,
        )
    }
    fn add(&self, source: TorrentSource, options: AddOptions) -> Result<String, TorrentError> {
        self.add_inner(source, options, false)
    }
    fn metadata(&self, id: &str) -> Result<Option<TorrentMetadata>, TorrentError> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let e = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(e)?;
        let stats = e.handle.stats();
        Ok(Some(TorrentMetadata {
            name: e.layout.name.clone(),
            infohash_v1: e.hash,
            total_size: e.layout.total_size,
            piece_length: e.layout.piece_length,
            files: e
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
                .collect(),
        }))
    }
    fn set_file_priorities(
        &self,
        id: &str,
        priorities: &[FilePriority],
    ) -> Result<(), TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let handle = {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let e = entries
                .get(id)
                .ok_or_else(|| TorrentError::NotFound(id.into()))?;
            ensure_active(e)?;
            // All-Skip only while paused (metadata-only) (C26).
            let all_skip = priorities.iter().all(|p| *p == FilePriority::Skip);
            if priorities.len() != e.priorities.len()
                || (all_skip && !matches!(e.handle.stats().state, TorrentStatsState::Paused))
            {
                return Err(TorrentError::Rejected("invalid file selection".into()));
            }
            e.handle.clone()
        };
        let selected = priorities
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (*p != FilePriority::Skip).then_some(i))
            .collect::<HashSet<_>>();
        // Entries lock is not held across the engine call (C20).
        // update_only_files rejects initializing torrents, so wait
        // out the initial piece check first (Play right after adding
        // a torrent hits this). Bounded like the update itself.
        let session = self.runtime.session.clone();
        let handle_for_update = handle.clone();
        self.runtime
            .run_timeout(
                async move {
                    handle_for_update.wait_until_initialized().await?;
                    session
                        .update_only_files(&handle_for_update, &selected)
                        .await
                },
                Duration::from_secs(180),
            )?
            .map_err(fail)?;
        handle
            .set_getrix_file_order(&file_order(priorities))
            .map_err(fail)?;
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = entries.get_mut(id) {
            e.priorities = priorities.to_vec();
        }
        Ok(())
    }
    fn set_sequential(&self, id: &str, sequential: bool) -> Result<(), TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        self.handle(id)?.set_getrix_sequential(sequential);
        Ok(())
    }
    fn pause(&self, id: &str) -> Result<(), TorrentError> {
        let _g = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let session = self.runtime.session.clone();
        let handle = self.handle(id)?;
        self.runtime
            .run_timeout(
                async move { session.pause(&handle).await },
                Duration::from_secs(60),
            )?
            .map_err(fail)?;
        if let Some(entry) = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(id)
        {
            entry.peer_samples.clear();
        }
        Ok(())
    }
    fn resume(&self, id: &str) -> Result<(), TorrentError> {
        let _g = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let session = self.runtime.session.clone();
        let handle = self.handle(id)?;
        self.runtime
            .run_timeout(
                async move { session.unpause(&handle).await },
                Duration::from_secs(60),
            )?
            .map_err(fail)
    }
    fn recheck(&self, id: &str) -> Result<(), TorrentError> {
        let _g = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let session = self.runtime.session.clone();
        let handle = self.handle(id)?;
        self.runtime
            .run_timeout(
                async move { session.getrix_recheck(&handle).await },
                Duration::from_secs(30 * 60),
            )?
            .map_err(fail)?;
        if let Some(entry) = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(id)
        {
            entry.peer_samples.clear();
        }
        Ok(())
    }
    fn remove(&self, id: &str, delete_files: bool) -> Result<(), TorrentError> {
        let _g = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let (engine_id, cleanup_pending, factory) = {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let entry = entries
                .get(id)
                .ok_or_else(|| TorrentError::NotFound(id.into()))?;
            (
                entry.handle.id(),
                entry.cleanup_pending,
                entry.factory.clone(),
            )
        };
        if !cleanup_pending {
            // Entries lock not held across the engine call (C20).
            let session = self.runtime.session.clone();
            self.runtime
                .run_timeout(
                    async move {
                        session
                            .delete(librqbit::api::TorrentIdOrHash::Id(engine_id), false)
                            .await
                    },
                    Duration::from_secs(60),
                )?
                .map_err(fail)?;
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = entries.get_mut(id) {
                entry.cleanup_pending = true;
            }
        }
        // Keep the stopped entry and its cleanup progress after a filesystem
        // error, allowing the caller to correct the problem and retry.
        if delete_files {
            factory.files().remove_known_files()?;
        }
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        Ok(())
    }
    fn set_global_limits(&self, limits: TorrentLimits) -> Result<(), TorrentError> {
        let _g = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let rates = to_rate(limits)?;
        self.runtime
            .session
            .ratelimits
            .set_download_bps(rates.download_bps);
        self.runtime
            .session
            .ratelimits
            .set_upload_bps(rates.upload_bps);
        Ok(())
    }
    fn set_torrent_limits(&self, id: &str, limits: TorrentLimits) -> Result<(), TorrentError> {
        let _g = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let rate = to_rate(limits)?;
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get_mut(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(entry)?;
        entry.handle.set_getrix_ratelimits(rate);
        entry.limits = limits;
        Ok(())
    }
    fn stats(&self, id: &str) -> Result<TorrentStats, TorrentError> {
        // Read path: no operation lock, so a slow add/recheck does
        // not block stats for other torrents (C20).
        let (handle, selected_bytes, total_bytes) = {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let e = entries
                .get(id)
                .ok_or_else(|| TorrentError::NotFound(id.into()))?;
            ensure_active(e)?;
            let selected = e
                .layout
                .files
                .iter()
                .zip(&e.priorities)
                .filter(|(_, p)| **p != FilePriority::Skip)
                .map(|(f, _)| f.length)
                .fold(0u64, u64::saturating_add);
            (e.handle.clone(), selected, e.layout.total_size)
        };
        let s = handle.stats();
        let state = match s.state {
            TorrentStatsState::Paused => TorrentState::Paused,
            TorrentStatsState::Initializing { .. } => TorrentState::Checking,
            // Finished selected subset is not full seeding (C26).
            TorrentStatsState::Live if s.finished && selected_bytes >= total_bytes => {
                TorrentState::Seeding
            }
            TorrentStatsState::Live => TorrentState::Downloading,
            TorrentStatsState::Error => TorrentState::Error,
        };
        let (down_speed, up_speed, peers) = s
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
        // During initialization librqbit's progress_bytes means bytes
        // examined, not verified payload. Do not present it as downloaded.
        let downloaded = if matches!(s.state, TorrentStatsState::Initializing { .. }) {
            0
        } else {
            s.progress_bytes
        };
        Ok(TorrentStats {
            state,
            downloaded,
            uploaded: s.uploaded_bytes,
            down_speed,
            up_speed,
            peers,
            error: s.error.as_deref().map(redact_error_text),
        })
    }
    fn pieces(&self, id: &str) -> Result<Option<TorrentPieces>, TorrentError> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(entry)?;
        Ok(crate::piece_snapshot(
            &entry.handle,
            entry.layout.pieces.len(),
        ))
    }
    fn peers(&self, id: &str) -> Result<Vec<TorrentPeer>, TorrentError> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get_mut(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(entry)?;
        let Some(live) = entry.handle.live() else {
            entry.peer_samples.clear();
            return Ok(Vec::new());
        };
        let now = Instant::now();
        let mut seen = HashSet::new();
        let mut peers = Vec::new();
        for (addr, peer) in live.per_peer_stats_snapshot(Default::default()).peers {
            // One malformed peer must not fail the whole call (C34).
            let Ok(address) = addr.parse::<SocketAddr>() else {
                continue;
            };
            seen.insert(address);
            let downloaded = peer.counters.fetched_bytes;
            let uploaded = peer.counters.uploaded_bytes;
            let (down_speed, up_speed) = match entry.peer_samples.get_mut(&address) {
                Some(sample) => peer_rates(sample, now, downloaded, uploaded),
                None => {
                    entry.peer_samples.insert(
                        address,
                        PeerSample {
                            at: now,
                            downloaded,
                            uploaded,
                        },
                    );
                    (None, None)
                }
            };
            peers.push(TorrentPeer {
                address,
                client: peer
                    .client_name
                    .map(|name| name.chars().filter(|c| !c.is_control()).take(128).collect()),
                pieces_have: peer.getrix_have_pieces,
                pieces_total: u32::try_from(entry.layout.pieces.len()).map_err(fail)?,
                transport: peer.conn_kind.map(|kind| kind.to_string()),
                peer_interested: peer.getrix_peer_interested,
                peer_choking_us: peer.getrix_peer_choking_us,
                down_speed,
                up_speed,
            });
        }
        entry
            .peer_samples
            .retain(|address, _| seen.contains(address));
        peers.sort_unstable_by_key(|p| p.address);
        Ok(peers)
    }
    fn add_tracker(&self, id: &str, value: &str) -> Result<(), TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get_mut(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(entry)?;
        if !matches!(entry.handle.stats().state, TorrentStatsState::Paused) {
            return Err(TorrentError::Rejected(
                "pause the torrent before adding a tracker".into(),
            ));
        }
        let tracker = validated_extra_trackers(&[value.to_owned()])?
            .pop()
            .ok_or_else(|| TorrentError::Rejected("tracker is invalid".into()))?;
        let parsed = url::Url::parse(&tracker).map_err(fail)?;
        let order = entry.handle.getrix_tracker_urls();
        if order.contains(&parsed) {
            return Err(TorrentError::Rejected("tracker already exists".into()));
        }
        if order.len() >= 64
            || order
                .iter()
                .map(|url| url.as_str().len())
                .sum::<usize>()
                .saturating_add(tracker.len())
                > 65536
        {
            return Err(TorrentError::Rejected("tracker limit exceeded".into()));
        }
        entry.handle.getrix_add_tracker(parsed).map_err(fail)?;
        let tier = entry.tracker_tiers.values().max().map_or(0, |max| max + 1);
        entry.tracker_tiers.insert(tracker, tier);
        Ok(())
    }

    fn remove_tracker(&self, id: &str, value: &str) -> Result<(), TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get_mut(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(entry)?;
        if !matches!(entry.handle.stats().state, TorrentStatsState::Paused) {
            return Err(TorrentError::Rejected(
                "pause the torrent before removing a tracker".into(),
            ));
        }
        let tracker = validated_extra_trackers(&[value.to_owned()])?
            .pop()
            .ok_or_else(|| TorrentError::Rejected("tracker is invalid".into()))?;
        let parsed = url::Url::parse(&tracker).map_err(fail)?;
        if !entry.handle.getrix_tracker_urls().contains(&parsed) {
            return Err(TorrentError::Rejected("tracker not found".into()));
        }
        entry.handle.getrix_remove_tracker(&parsed).map_err(fail)?;
        entry.tracker_tiers.remove(&tracker);
        Ok(())
    }

    fn reannounce(&self, id: &str) -> Result<(), TorrentError> {
        let _guard = self.operation.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get_mut(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(entry)?;
        if !matches!(entry.handle.stats().state, TorrentStatsState::Live) {
            return Err(TorrentError::Rejected(
                "torrent must be active to reannounce".into(),
            ));
        }
        if entry.handle.getrix_tracker_urls().is_empty() {
            return Err(TorrentError::Rejected("torrent has no trackers".into()));
        }
        let now = Instant::now();
        if entry
            .last_reannounce
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(5))
        {
            return Err(TorrentError::Rejected("reannounce is rate limited".into()));
        }
        entry.last_reannounce = Some(now);
        entry.handle.getrix_reannounce();
        Ok(())
    }

    fn trackers(&self, id: &str) -> Result<Vec<TorrentTracker>, TorrentError> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get(id)
            .ok_or_else(|| TorrentError::NotFound(id.into()))?;
        ensure_active(entry)?;
        let private = entry
            .handle
            .with_metadata(|metadata| metadata.info.info().private)
            .map_err(fail)?;
        let tracker_order = entry.handle.getrix_tracker_urls();
        let private_tracker = tracker_order.first();
        let mut trackers = tracker_order
            .iter()
            .map(|url| {
                let enabled = !private || private_tracker == Some(url);
                let observation = entry.handle.getrix_tracker_result(url);
                let status = observation.map(|result| {
                    if result.success {
                        "Last announce succeeded"
                    } else {
                        "Last announce failed"
                    }
                    .to_owned()
                });
                let raw_url = url.to_string();
                TorrentTracker {
                    tier: entry.tracker_tiers.get(&raw_url).copied().unwrap_or(0),
                    url: redact_tracker_url(url),
                    enabled,
                    status,
                    seeders: observation.and_then(|result| result.seeders),
                    leechers: observation.and_then(|result| result.leechers),
                    last_announce_unix: observation.and_then(|result| result.last_announce_unix),
                }
            })
            .collect::<Vec<_>>();
        trackers.sort_by(|a, b| (a.tier, &a.url).cmp(&(b.tier, &b.url)));
        Ok(trackers)
    }
}

/// Validate the global proxy for torrent use: SOCKS5 only.
fn validate_torrent_proxy(proxy: Option<String>) -> Result<Option<String>, TorrentError> {
    let Some(raw) = proxy else { return Ok(None) };
    let parsed = dm_core::proxy::parse_proxy_url(&raw)
        .map_err(|e| TorrentError::Rejected(format!("invalid proxy: {e}")))?;
    if !parsed.is_socks() {
        return Err(TorrentError::Rejected(format!(
            "torrents need a SOCKS5 proxy; the configured {} proxy cannot carry peer traffic, so torrents are blocked instead of connecting directly. Change the proxy in Settings to socks5://… or turn it off.",
            parsed.scheme
        )));
    }
    Ok(Some(parsed.url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_address_policy() {
        for bad in [
            "http://127.0.0.1:8080/announce",
            "udp://192.168.1.1:6969/announce",
            "http://localhost/announce",
            "https://[::1]/announce",
            "ftp://tracker.example/announce",
            "https://tracker.example/announce#frag",
        ] {
            let url = url::Url::parse(bad).unwrap();
            assert!(validate_tracker_url(&url).is_err(), "{bad}");
        }
        let url = url::Url::parse("udp://tracker.example:6969/announce").unwrap();
        assert!(validate_tracker_url(&url).is_ok());
    }

    #[test]
    fn extra_trackers_deduped() {
        let out = validated_extra_trackers(&[
            "udp://tracker.example:6969/announce".into(),
            "udp://tracker.example:6969/announce".into(),
        ])
        .unwrap();
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn sanitized_magnet_only_xt_and_first_tracker() {
        let magnet = sanitized_magnet(
            &[0xab; 20],
            Some(&"udp://tracker.example:6969/announce".to_string()),
        );
        assert!(magnet.starts_with("magnet:?xt=urn:btih:abab"));
        assert!(magnet.contains("&tr=udp%3A%2F%2Ftracker.example"));
        assert!(!magnet.contains("so="));
    }

    #[test]
    fn tracker_output_redacted() {
        let url =
            url::Url::parse("https://user:pass@tracker.example/announce?passkey=secret123&x=1")
                .unwrap();
        let out = redact_tracker_url(&url);
        assert!(!out.contains("secret123"), "{out}");
        assert!(!out.contains("pass@"), "{out}");
        assert!(out.contains("[redacted]"));
    }

    #[test]
    fn torrent_proxy_must_be_socks5() {
        assert_eq!(validate_torrent_proxy(None).unwrap(), None);
        assert_eq!(
            validate_torrent_proxy(Some("socks5h://127.0.0.1:1080".into())).unwrap(),
            Some("socks5h://127.0.0.1:1080".into())
        );
        // HTTP proxy: fail closed, never direct.
        let err = validate_torrent_proxy(Some("http://127.0.0.1:8080".into())).unwrap_err();
        assert!(err.to_string().contains("SOCKS5"), "{err}");
        assert!(validate_torrent_proxy(Some("socks5://127.0.0.1".into())).is_err());
    }

    #[test]
    fn proxied_session_has_no_listener() {
        // Session creation must not contact the proxy; a dead
        // loopback proxy is fine. No listener = no direct incoming
        // peer connections bypassing the proxy.
        let backend = RqbitBackend::with_network_options_and_proxy(
            Vec::new(),
            None,
            0,
            true,
            Some("socks5://127.0.0.1:9".into()),
        )
        .unwrap();
        assert!(backend.listen_addr().is_none());
    }

    #[test]
    fn rate_limits_clamped_not_rejected() {
        assert!(to_rate(TorrentLimits {
            download_bps: u64::MAX,
            upload_bps: 0,
        })
        .is_ok());
    }

    /// Legal-torrent streaming proof with self-created content: one
    /// backend seeds over loopback, another streams the video file
    /// (read + seek near the end) while the download is still
    /// incomplete, throttled so it cannot finish first. Ignored by
    /// default because it runs a real peer transfer; run with
    /// `cargo test -p dm-torrent streams_before_download_completes -- --ignored --nocapture`.
    #[test]
    #[ignore = "real loopback peer transfer; run explicitly"]
    fn streams_before_download_completes() {
        use sha1::{Digest, Sha1};
        use std::io::{Read as _, Seek as _, SeekFrom};

        fn bstr(out: &mut Vec<u8>, value: &[u8]) {
            out.extend_from_slice(value.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(value);
        }
        // 16 MiB of deterministic "video" + a small subtitle file.
        let video: Vec<u8> = (0..16 * 1024 * 1024u32)
            .map(|i| (i.wrapping_mul(31) % 251) as u8)
            .collect();
        let srt = b"1\n00:00:01,000 --> 00:00:02,000\nHello\n".to_vec();
        let piece_length = 256 * 1024u64;
        let mut pieces = Vec::new();
        let mut all = video.clone();
        all.extend_from_slice(&srt);
        for chunk in all.chunks(piece_length as usize) {
            pieces.extend_from_slice(&Sha1::digest(chunk));
        }
        let mut info = Vec::new();
        info.extend_from_slice(b"d5:filesl");
        for (name, len) in [("movie.mp4", video.len()), ("movie.srt", srt.len())] {
            info.extend_from_slice(b"d6:lengthi");
            info.extend_from_slice(len.to_string().as_bytes());
            info.extend_from_slice(b"e4:pathl");
            bstr(&mut info, name.as_bytes());
            info.extend_from_slice(b"ee");
        }
        info.extend_from_slice(b"e4:name9:LegalTest12:piece lengthi");
        info.extend_from_slice(piece_length.to_string().as_bytes());
        info.extend_from_slice(b"e6:pieces");
        bstr(&mut info, &pieces);
        info.push(b'e');
        let mut metainfo = b"d4:info".to_vec();
        metainfo.extend_from_slice(&info);
        metainfo.push(b'e');

        let seed_dir = tempfile::tempdir().unwrap();
        let seed_root = seed_dir.path().join("LegalTest");
        std::fs::create_dir_all(&seed_root).unwrap();
        std::fs::write(seed_root.join("movie.mp4"), &video).unwrap();
        std::fs::write(seed_root.join("movie.srt"), &srt).unwrap();
        // Safe storage rejects group/world-writable torrent paths;
        // the test harness umask may create them that way.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [
                seed_dir.path().to_path_buf(),
                seed_root.clone(),
                seed_root.join("movie.mp4"),
                seed_root.join("movie.srt"),
            ] {
                let mode = if path.is_dir() { 0o700 } else { 0o600 };
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        }

        let seeder = RqbitBackend::with_network_options(Vec::new(), None, 0, false).unwrap();
        let seed_id = seeder
            .restore(
                metainfo.clone(),
                AddOptions {
                    save_path: seed_dir.path().to_path_buf(),
                    paused: false,
                },
            )
            .unwrap();
        // Throttle upload so the leecher cannot finish before the
        // stream reads below (16 MiB at 2 MiB/s).
        seeder
            .set_torrent_limits(
                &seed_id,
                TorrentLimits {
                    download_bps: 0,
                    upload_bps: 2 * 1024 * 1024,
                },
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let stats = seeder.stats(&seed_id).unwrap();
            if stats.downloaded >= all.len() as u64 {
                break;
            }
            assert!(Instant::now() < deadline, "seeder never verified: {stats:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
        let seed_addr = seeder.listen_addr().expect("seeder listener");
        let seed_addr = SocketAddr::from(([127, 0, 0, 1], seed_addr.port()));

        let leech_dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                leech_dir.path(),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let leecher = RqbitBackend::with_initial_peers(vec![seed_addr]).unwrap();
        let leech_id = leecher
            .add(
                TorrentSource::Metainfo(metainfo),
                AddOptions {
                    // Fresh adds create the job folder themselves.
                    save_path: leech_dir.path().join("job"),
                    paused: true,
                },
            )
            .unwrap();
        // No wait for the initial check: set_file_priorities must
        // handle an initializing torrent (Play right after add).
        leecher
            .set_file_priorities(&leech_id, &[FilePriority::High, FilePriority::Normal])
            .unwrap();
        leecher.set_sequential(&leech_id, true).unwrap();
        leecher.resume(&leech_id).unwrap();

        let before = leecher.stats(&leech_id).unwrap().downloaded;
        assert!(
            before < video.len() as u64,
            "download finished before streaming started ({before} bytes)"
        );
        let mut stream = leecher.open_file_stream(&leech_id, 0).unwrap();
        assert_eq!(stream.len(), video.len() as u64);
        let mut head = vec![0u8; 64 * 1024];
        stream.read_exact(&mut head).unwrap();
        assert_eq!(head, video[..64 * 1024]);
        let mid = leecher.stats(&leech_id).unwrap().downloaded;
        println!(
            "streaming proof: downloaded {before} B at open, {mid} B after first read, \
             file {} B",
            video.len()
        );
        // Seek near the end: the priority window must fetch those
        // pieces ahead of the sequential queue.
        let tail_at = video.len() as u64 - 1000;
        stream.seek(SeekFrom::Start(tail_at)).unwrap();
        let mut tail = vec![0u8; 1000];
        stream.read_exact(&mut tail).unwrap();
        assert_eq!(tail, video[tail_at as usize..]);
        drop(stream);

        // Subtitle file streams too.
        let mut sub = leecher.open_file_stream(&leech_id, 1).unwrap();
        let mut sub_bytes = Vec::new();
        sub.read_to_end(&mut sub_bytes).unwrap();
        assert_eq!(sub_bytes, srt);
        drop(sub);

        leecher.remove(&leech_id, true).unwrap();
        seeder.remove(&seed_id, false).unwrap();
    }
}
