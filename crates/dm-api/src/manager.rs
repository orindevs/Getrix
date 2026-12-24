//! Queue manager (docs/03): owns the store and the running
//! engine downloads, enforces parallel limits, auto-starts queued items,
//! persists progress/segments about once per second, and restores
//! interrupted downloads on startup.
//!
//! The engine keeps its `.part.json` sidecar as the crash journal; the
//! manager mirrors completed ranges into the `segments` table and
//! progress into `downloads`, so a restart can restore every row and
//! the engine resumes from the sidecar (docs/02 section 5).

use crate::when_done::{Countdown, CountdownEvent, Executor};
use crate::when_done_setting::{self, WhenDone};
use dm_core::{scheme_accepted, url_host, DmError, DownloadState};
use dm_engine::{
    probe::{probe_client_with_proxy_guarded, probe_with_headers, url_needs_ssrf_guard},
    start, DownloadOptions, EngineError, Running, Sidecar,
};
use dm_store::{DownloadRow, ListFilter, NewDownload, SegmentRow, Store, StoreError};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::stop_intent::{StopIntent, StopIntentState};

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
use dm_torrent::{
    rqbit_backend::RqbitBackend, AddOptions as TorrentAddOptions, FilePriority, TorrentBackend,
    TorrentLimits, TorrentSource, TorrentState,
};

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
#[derive(Default)]
struct TorrentRuntime {
    backend: Option<Arc<RqbitBackend>>,
    jobs: HashMap<String, String>,
    // A failed DB handoff plus an unconfirmed engine stop blocks all dispatch.
    dispatch_blocked: bool,
}
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn torrent_error(error: dm_torrent::TorrentError) -> DmError {
    DmError::new("torrent_error", error.to_string())
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn torrent_priorities(payload: &serde_json::Value) -> Result<Vec<FilePriority>, DmError> {
    let values = payload
        .get("priorities")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| DmError::new("invalid", "priorities must be an array"))?;
    values
        .iter()
        .map(|v| match v.as_str() {
            Some("skip") => Ok(FilePriority::Skip),
            Some("normal") => Ok(FilePriority::Normal),
            Some("high") => Ok(FilePriority::High),
            _ => Err(DmError::new("invalid", "Invalid file priority")),
        })
        .collect()
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn torrent_limits(payload: &serde_json::Value) -> Result<TorrentLimits, DmError> {
    let download_bps = payload
        .get("download_bps")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| DmError::new("invalid", "download_bps must be an unsigned integer"))?;
    let upload_bps = payload
        .get("upload_bps")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| DmError::new("invalid", "upload_bps must be an unsigned integer"))?;
    if download_bps > 1_000_000_000 || upload_bps > 1_000_000_000 {
        return Err(DmError::new(
            "invalid",
            "Torrent speed limits must not exceed 1000000000 bytes per second",
        ));
    }
    Ok(TorrentLimits {
        download_bps,
        upload_bps,
    })
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn torrent_sequential(payload: &serde_json::Value) -> Result<bool, DmError> {
    payload
        .get("sequential")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| DmError::new("invalid", "sequential must be boolean"))
}

const BOUNDARY_STOPS_ENABLED: bool = false;

// Inspect the link itself, not its target. Windows directory junctions and
// other reparse points can present as directories even when not symlinks.
#[cfg(windows)]
fn recovery_directory_usable(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    metadata.file_type().is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

#[cfg(not(windows))]
fn recovery_directory_usable(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_dir()
}

/// Per-download control block shared between manager and monitor thread.
struct RunCtl {
    /// Manager -> monitor: ask the engine to stop.
    cancel: AtomicBool,
    /// What to record when the engine stops.
    intent: Mutex<StopIntentState>,
    /// Queue the download belongs to (for parallel-limit accounting).
    queue_id: String,
    /// Shared budget for this queue for the lifetime of this run.
    queue_bandwidth: Arc<dm_engine::bandwidth::BandwidthBudget>,
    /// Monitor thread handle (joined on shutdown).
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// Countdown notification delivered only to the desktop application.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WhenDoneEvent {
    /// Number of whole seconds remaining.
    Remaining { seconds: u64, action: &'static str },
    /// A pending action was cancelled.
    Cancelled,
    /// The action was dispatched (OS acceptance is not guaranteed).
    Dispatched,
    /// Dispatch failed or queue state could not be read safely.
    Error { message: String },
}

#[derive(Default)]
struct WhenDoneState {
    enabled: bool,
    suppressed: bool,
    countdown: Countdown,
    events: Vec<WhenDoneEvent>,
}

impl WhenDoneState {
    fn work_started(&mut self) {
        if !self.enabled {
            return;
        }
        self.suppressed = false;
        if let Some(CountdownEvent::Cancelled) =
            self.countdown.tick(Duration::ZERO, true, &WhenDone::None)
        {
            self.events.push(WhenDoneEvent::Cancelled);
        }
    }
    fn cancel(&mut self) {
        self.suppressed = true;
        if self.countdown.cancel().is_some() {
            self.events.push(WhenDoneEvent::Cancelled);
        }
    }
}

/// The queue manager: store + running downloads + scheduling.
/// Always used behind `Arc` (created via [`DownloadManager::shared`])
/// so monitor threads can re-enter `pump` when a slot frees.
pub struct DownloadManager {
    store: Arc<Mutex<Store>>,
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    torrents: Mutex<TorrentRuntime>,
    /// Lazily started loopback stream endpoint for torrent playback.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    stream_server: Mutex<Option<Arc<crate::torrent_stream::StreamServer>>>,
    running: Arc<Mutex<HashMap<String, Arc<RunCtl>>>>,
    self_arc: Mutex<Option<std::sync::Weak<DownloadManager>>>,
    stopped: AtomicBool,
    when_done: Mutex<WhenDoneState>,
    scheduler_started: AtomicBool,
    global_bandwidth: Arc<dm_engine::bandwidth::BandwidthBudget>,
    queue_bandwidths: Mutex<HashMap<String, Arc<dm_engine::bandwidth::BandwidthBudget>>>,
}

impl DownloadManager {
    /// Shared store handle (command dispatch locks it per operation).
    pub fn store(&self) -> &Arc<Mutex<Store>> {
        &self.store
    }

    /// First run: seed the IDM-style category set (Compressed, Documents,
    /// Music, Programs, Video, Other) once, guarded by a settings marker
    /// so a later user deletion does not resurrect them. Missing names
    /// are added even if an earlier seed crashed half-way.
    fn seed_default_categories(&self) {
        const DEFAULTS: [&str; 6] = [
            "Compressed",
            "Documents",
            "Music",
            "Programs",
            "Video",
            "Other",
        ];
        let store = self.lock_store();
        if store
            .get_setting("categories_seeded")
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
        let existing = store.list_categories().unwrap_or_default();
        for name in DEFAULTS {
            if !existing.iter().any(|c| c.name.eq_ignore_ascii_case(name))
                && store.create_category(name, None).is_err()
            {
                return; // retry on next start; marker stays unset
            }
        }
        let _ = store.set_setting("categories_seeded", "1");
    }

    fn lock_store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Enable desktop-only countdown observation; it remains disabled for headless clients.
    pub fn enable_when_done(&self) {
        let _store = self.lock_store();
        self.when_done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enabled = true;
    }

    /// Persist a setting and disarm any countdown based on the previous setting.
    pub fn set_when_done(&self, value: &WhenDone) -> Result<(), DmError> {
        let store = self.lock_store();
        when_done_setting::set(&store, value).map_err(|e| e.to_dm_error())?;
        let mut state = self.when_done.lock().unwrap_or_else(|e| e.into_inner());
        if state.countdown.setting_changed().is_some() {
            state.events.push(WhenDoneEvent::Cancelled);
        }
        Ok(())
    }

    /// Cancel and suppress the countdown until new work starts.
    pub fn cancel_when_done(&self) {
        let _store = self.lock_store();
        self.when_done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
    }

    /// Advance the countdown using monotonic time. Queue inspection, cancellation,
    /// configuration changes and process dispatch are serialized by the store lock.
    /// The executor must return promptly and must not re-enter the manager.
    pub fn tick_when_done(&self, now: Duration, executor: &dyn Executor) -> Vec<WhenDoneEvent> {
        let store = self.lock_store();
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = self.when_done.lock().unwrap_or_else(|e| e.into_inner());
        if !state.enabled || self.stopped.load(Ordering::SeqCst) {
            return std::mem::take(&mut state.events);
        }
        let observe = (|| -> Result<(bool, WhenDone), StoreError> {
            let mut busy = !running.is_empty()
                || store.has_scheduler_paused_downloads()?
                || store.has_unconfirmed_completions()?;
            #[cfg(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                windows
            ))]
            {
                busy |= self
                    .torrents
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .dispatch_blocked;
            }
            for status in [
                DownloadState::Queued,
                DownloadState::Probing,
                DownloadState::Downloading,
                DownloadState::Merging,
                DownloadState::Verifying,
            ] {
                busy |= !store
                    .list_downloads(&ListFilter {
                        state: Some(status),
                        limit: 1,
                        ..Default::default()
                    })?
                    .is_empty();
            }
            Ok((busy, when_done_setting::get(&store)?))
        })();
        match observe {
            Err(_) => {
                state.cancel();
                state.events.push(WhenDoneEvent::Error {
                    message: "unable to safely read queue or when-done setting".into(),
                });
            }
            Ok((busy, setting)) if !state.suppressed => {
                match state.countdown.tick(now, busy, &setting) {
                    Some(CountdownEvent::Remaining(seconds)) => {
                        state.events.push(WhenDoneEvent::Remaining {
                            seconds,
                            action: match setting {
                                WhenDone::None => "none",
                                WhenDone::QuitApp => "quit_app",
                                WhenDone::Sleep => "sleep",
                                WhenDone::Hibernate => "hibernate",
                                WhenDone::Shutdown => "shutdown",
                                WhenDone::RunCommand { .. } => "run_command",
                            },
                        })
                    }
                    Some(CountdownEvent::Cancelled) => state.events.push(WhenDoneEvent::Cancelled),
                    Some(CountdownEvent::Ready(action)) => {
                        // Keep queue and countdown locks until dispatch: a newly queued
                        // download or cancellation must linearize before or after it.
                        match executor.execute(&action) {
                            Ok(()) => state.events.push(WhenDoneEvent::Dispatched),
                            Err(message) => state.events.push(WhenDoneEvent::Error { message }),
                        }
                    }
                    None => {}
                }
            }
            Ok(_) => {}
        }
        std::mem::take(&mut state.events)
    }

    /// Boot-time restore (docs/03 acceptance): rows left in
    /// `probing`/`downloading` by a crash/exit go to `paused`, then back
    /// to `queued` when `auto_resume` is configured. Queued rows stay
    /// queued; the pump then restarts work (the engine resumes from the
    /// sidecar). User-paused rows stay paused.
    pub fn restore(&self) -> Result<(), DmError> {
        self.restore_with_resume_suppressed(false)
    }

    /// Recover interrupted rows without auto-requeuing them for this startup.
    /// This does not change the stored preference or stop already-queued work.
    pub fn restore_without_auto_resume(&self) -> Result<(), DmError> {
        self.restore_with_resume_suppressed(true)
    }

    fn restore_with_resume_suppressed(&self, suppress_auto_resume: bool) -> Result<(), DmError> {
        self.seed_default_categories();
        let store = self.lock_store();
        if !self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            return Err(DmError::new(
                "download_running",
                "Cannot recover while downloads are running",
            ));
        }
        let mut active = Vec::new();
        for state in [
            DownloadState::Probing,
            DownloadState::Downloading,
            DownloadState::Merging,
            DownloadState::Verifying,
        ] {
            let mut offset = 0;
            loop {
                let page = store
                    .list_downloads(&ListFilter {
                        state: Some(state),
                        limit: 256,
                        offset,
                        ..Default::default()
                    })
                    .map_err(|e| e.to_dm_error())?;
                let len = page.len();
                active.extend(page);
                if len < 256 {
                    break;
                }
                offset += len as i64;
            }
        }
        let auto = if suppress_auto_resume {
            false
        } else {
            store.auto_resume().map_err(|e| e.to_dm_error())?
        };
        for row in &active {
            // Do not reinterpret torrent paths as HTTP sidecars. Reopening is
            // explicit and rechecks data; automatic torrent recovery is deferred.
            if row.source == "torrent" {
                store
                    .update_state(&row.id, DownloadState::Paused)
                    .map_err(|e| e.to_dm_error())?;
                continue;
            }
            // Neither a destination nor a proof-name collision establishes
            // ownership, but either makes automatic resumption unsafe.
            let publication_ambiguous = if let Some(filename) = &row.filename {
                let path = PathBuf::from(&row.save_path)
                    .join(dm_engine::util::sanitize_filename(filename));
                let inspect = |p: &std::path::Path| -> Result<bool, DmError> {
                    match std::fs::symlink_metadata(p) {
                        Ok(_) => Ok(true),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                        Err(_) => Err(DmError::retryable(
                            "recovery_io",
                            "Cannot safely inspect publication artifacts",
                            "Check destination folder permissions and retry recovery",
                        )),
                    }
                };
                // An absent destination directory is not evidence that a
                // formerly published entry was absent: the directory itself
                // may have been moved. A final-component symlink likewise
                // cannot establish the original directory identity. This is
                // conservative; it does not prove an existing directory is
                // the same one used by the interrupted writer.
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(std::path::Path::new("."));
                let parent_usable = match std::fs::symlink_metadata(parent) {
                    Ok(m) => recovery_directory_usable(&m),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                    Err(_) => {
                        return Err(DmError::retryable(
                            "recovery_io",
                            "Cannot safely inspect publication directory",
                            "Check destination folder permissions and retry recovery",
                        ))
                    }
                };
                if !parent_usable {
                    true
                } else {
                    let dest_exists = inspect(&path)?;
                    let proof_exists = if let Some(run_id) = &row.run_id {
                        let proof =
                            dm_engine::publication::proof_path(&path, run_id).map_err(|_| {
                                DmError::new("recovery_io", "Invalid publication run identity")
                            })?;
                        inspect(&proof)?
                    } else {
                        false
                    };
                    // An interrupted modern run whose partial has
                    // vanished may have published in a directory since moved
                    // away and replaced. Absence is not proof of that, but it
                    // must not silently trigger an automatic retry. Early
                    // engine startup can also legitimately have no partial.
                    // A present partial does NOT establish directory identity.
                    let missing_partial = if row.run_id.is_some() {
                        let mut partial = path.as_os_str().to_owned();
                        partial.push(".part");
                        !inspect(std::path::Path::new(&partial))?
                    } else {
                        false
                    };
                    dest_exists || proof_exists || missing_partial
                }
            } else {
                // Current engines persist filename before they start, but a
                // downloading row with missing metadata may come from an old
                // or damaged store. Do not assume its destination is absent.
                // An early probing row may legitimately lack a filename.
                row.state == DownloadState::Downloading
            };
            store
                .recover_interrupted_download(&row.id, row.generation, auto, publication_ambiguous)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| DmError::new("conflict", "download changed during recovery"))?;
        }
        drop(store);
        self.start_scheduler();
        self.pump();
        Ok(())
    }

    /// Number of downloads currently running.
    pub fn running_count(&self) -> usize {
        self.running.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Starts queued downloads while global and per-queue parallel
    /// limits allow. Called after every state change.
    pub fn pump(&self) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let store = self.lock_store();
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        // History retention: 0/absent = keep forever. Prune at most once an
        // hour so the pump's cadence never turns into per-tick DELETEs.
        {
            const PRUNE_INTERVAL_SECS: i64 = 3600;
            static LAST_HISTORY_PRUNE: std::sync::atomic::AtomicI64 =
                std::sync::atomic::AtomicI64::new(0);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let last = LAST_HISTORY_PRUNE.load(Ordering::Relaxed);
            if now.saturating_sub(last) >= PRUNE_INTERVAL_SECS
                && LAST_HISTORY_PRUNE
                    .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                if let Ok(Some(days)) = store.get_setting("history_retention_days") {
                    if let Ok(days) = days.parse::<i64>() {
                        if days > 0 {
                            let cutoff = now.saturating_sub(days.saturating_mul(86_400));
                            let _ = store.clear_history(Some(cutoff));
                        }
                    }
                }
            }
        }
        let schedules = match store.list_schedule_windows() {
            Ok(rows) => rows,
            // Fail closed rather than starting work when schedule state is unreadable.
            Err(_) => return,
        };
        let zone = match jiff::tz::TimeZone::try_system() {
            Ok(zone) => zone,
            Err(_) => return, // Never assume UTC if the local zone is unknown.
        };
        let minute = local_week_minute(&jiff::Timestamp::now().to_zoned_datetime(zone));
        // Evaluation and user commands share the store lock. Stops are only
        // requests here; the monitor persists a pause after engine confirmation.
        // Boundary stops remain gated until crash-safe in-flight intent and
        // end-to-end race coverage are complete.
        if BOUNDARY_STOPS_ENABLED && self.reconcile_schedule(&store, &schedules, minute).is_err() {
            return;
        }
        let profiles = match store.list_bandwidth_windows() {
            Ok(rows) => rows,
            Err(_) => return,
        };
        let base_global = match store.get_setting("global_speed_limit_bps") {
            Ok(v) => v.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0),
            Err(_) => return,
        };
        let queues = match store.list_queues() {
            Ok(rows) => rows,
            Err(_) => return,
        };
        self.global_bandwidth
            .set_rate(active_bandwidth_rate(&profiles, None, minute).unwrap_or(base_global));
        for q in &queues {
            let rate = active_bandwidth_rate(&profiles, Some(&q.id), minute)
                .unwrap_or(q.speed_limit_bps.max(0) as u64);
            self.queue_budget(&q.id, rate).set_rate(rate);
        }
        let global = store.max_parallel().unwrap_or(4);
        let queue_rates: HashMap<&str, u64> = queues
            .iter()
            .map(|q| {
                (
                    q.id.as_str(),
                    active_bandwidth_rate(&profiles, Some(&q.id), minute)
                        .unwrap_or(q.speed_limit_bps.max(0) as u64),
                )
            })
            .collect();
        let queue_limits: HashMap<String, i64> = queues
            .iter()
            .map(|q| (q.id.clone(), q.parallel_limit))
            .collect();

        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let mut active_total = running.len() as i64;
        let mut active_per_queue: HashMap<String, i64> = HashMap::new();
        for ctl in running.values() {
            *active_per_queue.entry(ctl.queue_id.clone()).or_insert(0) += 1;
        }
        #[cfg(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            windows
        ))]
        {
            let torrents = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            if torrents.dispatch_blocked {
                return;
            }
            for id in torrents.jobs.keys() {
                let row = match store.get_download(id) {
                    Ok(Some(row)) => row,
                    _ => return, // Unknown active ownership must not free a slot.
                };
                // Even an engine-reported error retains its slot until an
                // explicit confirmed stop/removal. Error does not prove that
                // all engine tasks have stopped.
                if row.state == DownloadState::Downloading {
                    active_total += 1;
                    *active_per_queue.entry(row.queue_id).or_insert(0) += 1;
                }
            }
        }

        // Starting an item removes it from the queued result set. Advance the
        // offset only past rows that remained queued, so no page is skipped.
        let mut offset = 0;
        loop {
            if global > 0 && active_total >= global {
                break;
            }
            let queued = match store.list_downloads(&ListFilter {
                state: Some(DownloadState::Queued),
                limit: 256,
                offset,
                ..Default::default()
            }) {
                Ok(rows) => rows,
                Err(_) => return,
            };
            let page_len = queued.len();
            if page_len == 0 {
                break;
            }
            let mut started = 0;
            for row in &queued {
                if !row.auto_start || !schedule_allows(&schedules, &row.queue_id, minute) {
                    continue;
                }
                if global > 0 && active_total >= global {
                    break;
                }
                let qlimit = queue_limits.get(&row.queue_id).copied().unwrap_or(0);
                let qactive = active_per_queue.get(&row.queue_id).copied().unwrap_or(0);
                if qlimit > 0 && qactive >= qlimit {
                    continue;
                }
                if running.contains_key(&row.id) {
                    continue;
                }
                if row.source == "torrent" {
                    #[cfg(any(
                        target_os = "linux",
                        target_os = "macos",
                        target_os = "android",
                        windows
                    ))]
                    {
                        match self.torrent_resume(&store, row) {
                            Ok(_) => {
                                active_total += 1;
                                started += 1;
                                *active_per_queue.entry(row.queue_id.clone()).or_insert(0) += 1;
                            }
                            Err(error) => {
                                if self
                                    .torrents
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .dispatch_blocked
                                {
                                    return;
                                }
                                if matches!(
                                    store.fail_torrent(&row.id, row.generation, &error),
                                    Ok(Some(_))
                                ) {
                                    started += 1;
                                }
                            }
                        }
                    }
                    continue;
                }
                // Record the start under the same lock used for final dispatch.
                self.when_done
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .work_started();
                // A fresh run identity and the Probing state commit together.
                let row_clone = match store.begin_download_run(&row.id, row.generation) {
                    Ok(Some(started)) => started,
                    Ok(None) | Err(_) => continue,
                };
                let ctl = Arc::new(RunCtl {
                    cancel: AtomicBool::new(false),
                    intent: Mutex::new(StopIntentState::default()),
                    queue_id: row.queue_id.clone(),
                    queue_bandwidth: self.queue_budget(
                        &row.queue_id,
                        *queue_rates.get(row.queue_id.as_str()).unwrap_or(&0),
                    ),
                    join: Mutex::new(None),
                });
                running.insert(row.id.clone(), ctl.clone());
                active_total += 1;
                started += 1;
                *active_per_queue.entry(row.queue_id.clone()).or_insert(0) += 1;

                let store_arc = self.store.clone();
                let running_arc = self.running.clone();
                let manager_arc = self.clone_handle();
                let ctl_clone = ctl.clone();
                let spawned = std::thread::Builder::new().spawn(move || {
                    // A panicking monitor must not leak its running entry
                    // or stall the queue: retire the row as failed (only
                    // if it did not already clean up) and re-pump.
                    let id = row_clone.id.clone();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        monitor_run(
                            store_arc.clone(),
                            running_arc.clone(),
                            manager_arc.clone(),
                            ctl_clone,
                            row_clone,
                        );
                    }));
                    if result.is_err() {
                        if running_arc
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains_key(&id)
                        {
                            finish_unsuccessful(
                                &store_arc,
                                &running_arc,
                                &id,
                                Some(DmError::retryable(
                                    "internal_error",
                                    "download stopped unexpectedly",
                                    "retry the download",
                                )),
                            );
                        }
                        manager_arc.pump();
                    }
                });
                match spawned {
                    Ok(join) => {
                        *ctl.join.lock().unwrap_or_else(|e| e.into_inner()) = Some(join);
                    }
                    Err(_) => {
                        // OS refused a thread while pump holds the store
                        // and running locks: fail the row inline instead
                        // of panicking (thread::spawn) or leaking it.
                        running.remove(&row.id);
                        let _ = store.set_error(
                            &row.id,
                            Some(&DmError::retryable(
                                "internal_error",
                                "could not start a download worker",
                                "retry the download",
                            )),
                        );
                        let _ = store.update_state(&row.id, DownloadState::Failed);
                    }
                }
            }
            if page_len < 256 {
                break;
            }
            offset += (page_len - started) as i64;
        }
    }

    /// Strong self-handle for monitor threads to re-enter `pump`.
    fn clone_handle(&self) -> Arc<DownloadManager> {
        self.self_arc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .expect("DownloadManager must be created via DownloadManager::shared")
            .upgrade()
            .expect("DownloadManager dropped while monitors still running")
    }

    /// Creates the manager inside an `Arc` (required for monitor threads).
    pub fn shared(store: Store) -> Arc<Self> {
        let rate = store
            .get_setting("global_speed_limit_bps")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let mgr = Arc::new(Self {
            store: Arc::new(Mutex::new(store)),
            #[cfg(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                windows
            ))]
            torrents: Mutex::new(TorrentRuntime::default()),
            #[cfg(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                windows
            ))]
            stream_server: Mutex::new(None),
            running: Arc::new(Mutex::new(HashMap::new())),
            self_arc: Mutex::new(None),
            stopped: AtomicBool::new(false),
            when_done: Mutex::new(WhenDoneState::default()),
            scheduler_started: AtomicBool::new(false),
            global_bandwidth: Arc::new(dm_engine::bandwidth::BandwidthBudget::new(rate)),
            queue_bandwidths: Mutex::new(HashMap::new()),
        });
        *mgr.self_arc.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(&mgr));
        mgr
    }

    fn queue_budget(&self, id: &str, rate: u64) -> Arc<dm_engine::bandwidth::BandwidthBudget> {
        let mut budgets = self
            .queue_bandwidths
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        budgets
            .entry(id.to_owned())
            .or_insert_with(|| Arc::new(dm_engine::bandwidth::BandwidthBudget::new(rate)))
            .clone()
    }

    // Caller holds the store lock. Torrent jobs may start outside pump, so
    // initialize the effective scheduled rates before they can request pieces.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn torrent_queue_budget(
        &self,
        store: &Store,
        queue_id: &str,
    ) -> Result<Arc<dm_engine::bandwidth::BandwidthBudget>, DmError> {
        let queue = store
            .get_queue(queue_id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", "queue not found"))?;
        let windows = store
            .list_bandwidth_windows()
            .map_err(|e| e.to_dm_error())?;
        let global = store
            .get_setting("global_speed_limit_bps")
            .map_err(|e| e.to_dm_error())?
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let zone = jiff::tz::TimeZone::try_system().map_err(|_| {
            DmError::new(
                "timezone_unavailable",
                "Cannot determine local timezone for bandwidth schedules",
            )
        })?;
        let minute = local_week_minute(&jiff::Timestamp::now().to_zoned_datetime(zone));
        self.global_bandwidth
            .set_rate(active_bandwidth_rate(&windows, None, minute).unwrap_or(global));
        let rate = active_bandwidth_rate(&windows, Some(queue_id), minute)
            .unwrap_or(queue.speed_limit_bps.max(0) as u64);
        let budget = self.queue_budget(queue_id, rate);
        budget.set_rate(rate);
        Ok(budget)
    }

    /// Persist and immediately apply a queue's shared payload rate.
    pub fn set_queue_speed_limit(
        &self,
        id: &str,
        rate: i64,
    ) -> Result<dm_store::QueueRow, DmError> {
        let store = self.lock_store();
        store
            .set_queue_speed_limit(id, rate)
            .map_err(|e| e.to_dm_error())?;
        let row = store
            .get_queue(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", "queue not found"))?;
        drop(store);
        self.pump();
        Ok(row)
    }

    /// Move an idle download. Running downloads must be paused first so their
    /// active queue accounting and bandwidth budget cannot become stale.
    pub fn move_to_queue(
        &self,
        id: &str,
        queue_id: &str,
        position: Option<i64>,
    ) -> Result<DownloadRow, DmError> {
        let store = self.lock_store();
        let row = store
            .get_download(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", "download not found"))?;
        if store
            .get_queue(queue_id)
            .map_err(|e| e.to_dm_error())?
            .is_none()
        {
            return Err(DmError::new("not_found", "queue not found"));
        }
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            windows
        ))]
        if row.source == "torrent"
            && row.queue_id != queue_id
            && self
                .torrents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .jobs
                .contains_key(id)
        {
            return Err(DmError::new(
                "torrent_queue_change_unsupported",
                "Moving a managed torrent between queues is not yet supported",
            ));
        }
        if row.queue_id != queue_id && running.contains_key(id) {
            return Err(DmError::new(
                "download_running",
                "Pause the download before moving it to another queue",
            ));
        }
        store
            .move_to_queue(id, queue_id, position)
            .map_err(|e| e.to_dm_error())?;
        drop(running);
        let moved = store
            .get_download(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", "download not found"))?;
        drop(store);
        self.pump();
        Ok(moved)
    }

    /// Delete an idle queue. Running downloads must be paused first.
    pub fn delete_queue(&self, id: &str) -> Result<(), DmError> {
        let store = self.lock_store();
        if store.get_queue(id).map_err(|e| e.to_dm_error())?.is_none() {
            return Err(DmError::new("not_found", "queue not found"));
        }
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            windows
        ))]
        {
            let torrents = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
            for torrent_id in torrents.jobs.keys() {
                if store
                    .get_download(torrent_id)
                    .map_err(|e| e.to_dm_error())?
                    .is_some_and(|row| row.queue_id == id)
                {
                    return Err(DmError::new(
                        "queue_running",
                        "Remove managed torrents from this queue before deleting it",
                    ));
                }
            }
        }
        if running.values().any(|ctl| ctl.queue_id == id) {
            return Err(DmError::new(
                "queue_running",
                "Pause downloads in this queue before deleting it",
            ));
        }
        store.delete_queue(id).map_err(|e| e.to_dm_error())?;
        self.queue_bandwidths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        drop(running);
        drop(store);
        self.pump();
        Ok(())
    }

    // Caller holds the store lock. Snapshot paused rows before updating them so
    // OFFSET pagination is stable, then arbitrate runs under the same lock.
    fn reconcile_schedule(
        &self,
        store: &Store,
        schedules: &[dm_store::ScheduleWindowRow],
        minute: u16,
    ) -> Result<(), StoreError> {
        let mut offset = 0;
        let mut paused = Vec::new();
        loop {
            let page = store.list_downloads(&ListFilter {
                state: Some(DownloadState::Paused),
                offset,
                limit: 256,
                ..Default::default()
            })?;
            let len = page.len();
            paused.extend(
                page.into_iter()
                    .filter(|r| r.pause_reason == dm_store::PauseReason::Scheduler),
            );
            if len < 256 {
                break;
            }
            offset += len as i64;
        }
        for row in paused {
            if schedule_allows(schedules, &row.queue_id, minute) {
                store.compare_and_set_download_state(
                    &row.id,
                    row.generation,
                    DownloadState::Queued,
                    dm_store::PauseReason::None,
                    row.manual_start,
                )?;
            }
        }
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        for (id, ctl) in running.iter() {
            if !schedule_allows(schedules, &ctl.queue_id, minute) {
                let row = match store.get_download(id)? {
                    Some(row) => row,
                    None => continue,
                };
                if !matches!(
                    row.state,
                    DownloadState::Probing | DownloadState::Downloading
                ) {
                    continue;
                }
                let mut intent = ctl.intent.lock().unwrap_or_else(|e| e.into_inner());
                // Never rewrite a durable or in-memory request: in particular,
                // the scheduler must not race a user pause or cancellation.
                if row.pending_stop != dm_store::PendingStop::None
                    || !intent.can_request_scheduler_pause(false)
                {
                    continue;
                }
                store
                    .compare_and_set_pending_stop(
                        id,
                        row.generation,
                        dm_store::PendingStop::SchedulerPause,
                    )?
                    .ok_or_else(|| StoreError::Invalid("stale scheduler stop request".into()))?;
                // The intent lock remains held from the eligibility check
                // through durable recording, so a successful compare-and-set
                // must still be installable in memory.
                let installed = intent.request_scheduler_pause_if_closed(false);
                debug_assert!(installed);
                ctl.cancel.store(true, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    fn start_scheduler(&self) {
        if self.scheduler_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(weak) = self
            .self_arc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
        else {
            self.scheduler_started.store(false, Ordering::SeqCst);
            return;
        };
        let spawned = std::thread::Builder::new().spawn(move || loop {
            std::thread::sleep(Duration::from_secs(10));
            let Some(manager) = weak.upgrade() else { break };
            if manager.stopped.load(Ordering::SeqCst) {
                break;
            }
            // One panicking pump must not kill scheduling forever.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| manager.pump()));
        });
        if spawned.is_err() {
            // Allow a later pump/restore to retry starting it.
            self.scheduler_started.store(false, Ordering::SeqCst);
        }
    }

    // An engine change and SQLite write cannot be atomic. Restore the prior
    // live value on either error; if rollback itself fails, block dispatch
    // until restart because engine and persisted controls may differ.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn persist_torrent_control(
        runtime: &mut TorrentRuntime,
        store: &Store,
        id: &str,
        record: &dm_store::TorrentResumeRecord,
        apply: impl FnOnce() -> Result<(), dm_torrent::TorrentError>,
        rollback: impl FnOnce() -> Result<(), dm_torrent::TorrentError>,
    ) -> Result<(), DmError> {
        let result = apply().map_err(torrent_error).and_then(|()| {
            store
                .save_torrent_resume(id, record)
                .map_err(|e| e.to_dm_error())
        });
        if let Err(error) = result {
            if rollback().is_err() {
                runtime.dispatch_blocked = true;
                return Err(DmError::new(
                    "torrent_settings_inconsistent",
                    "Torrent settings could not be restored; restart before dispatching more work",
                ));
            }
            return Err(error);
        }
        Ok(())
    }

    // Editing an unopened stopped job changes only its restart record. It
    // does not create a backend or access the torrent's storage/network.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn update_offline_torrent_control(
        store: &Store,
        row: &DownloadRow,
        command: &str,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value, DmError> {
        if !matches!(row.state, DownloadState::Paused | DownloadState::Queued) {
            return Err(DmError::new(
                "torrent_not_running",
                "Resume the torrent to access its details",
            ));
        }
        if !matches!(
            command,
            "torrent_set_files"
                | "torrent_set_sequential"
                | "torrent_set_limits"
                | "torrent_add_tracker"
                | "torrent_remove_tracker"
        ) {
            return Err(DmError::new(
                "torrent_not_running",
                "Resume the torrent to access its details",
            ));
        }
        let mut record = store
            .torrent_resume(&row.id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| {
                DmError::new(
                    "invalid_torrent_record",
                    "Torrent restart record is missing",
                )
            })?;
        let (metadata, hash) = dm_torrent::metainfo::validate_with_infohash(&record.metainfo)
            .map_err(|_| {
                DmError::new(
                    "invalid_torrent_record",
                    "Stored torrent metadata is invalid",
                )
            })?;
        if record.expected_infohash != Some(hash) || metadata.files.len() != record.priorities.len()
        {
            return Err(DmError::new(
                "invalid_torrent_record",
                "Stored torrent identity or selection is invalid",
            ));
        }
        match command {
            "torrent_set_files" => {
                let priorities = torrent_priorities(payload)?;
                if priorities.len() != metadata.files.len()
                    || priorities.iter().all(|p| *p == FilePriority::Skip)
                {
                    return Err(DmError::new("invalid", "Invalid file selection"));
                }
                record.priorities = priorities
                    .iter()
                    .map(|p| match p {
                        FilePriority::Skip => 0,
                        FilePriority::Normal => 1,
                        FilePriority::High => 2,
                    })
                    .collect();
            }
            "torrent_add_tracker" | "torrent_remove_tracker" => {
                let value = payload
                    .get("url")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| DmError::new("invalid", "Missing tracker URL"))?;
                if command == "torrent_add_tracker" {
                    let tracker = dm_torrent::rqbit_backend::validate_tracker_addition(
                        &record.metainfo,
                        &record.magnet_trackers,
                        value,
                    )
                    .map_err(torrent_error)?;
                    record.magnet_trackers.push(tracker);
                } else {
                    let (_, metainfo, retained) =
                        dm_torrent::rqbit_backend::prepare_tracker_removal(
                            &record.metainfo,
                            &record.magnet_trackers,
                            value,
                        )
                        .map_err(torrent_error)?;
                    record.metainfo = metainfo;
                    record.magnet_trackers = retained;
                }
            }
            "torrent_set_sequential" => record.sequential = torrent_sequential(payload)?,
            "torrent_set_limits" => {
                let limits = torrent_limits(payload)?;
                record.download_limit_bps = limits.download_bps;
                record.upload_limit_bps = limits.upload_bps;
            }
            _ => return Err(DmError::new("invalid", "Unknown torrent command")),
        }
        store
            .save_torrent_resume(&row.id, &record)
            .map_err(|e| e.to_dm_error())?;
        if command == "torrent_add_tracker" {
            Ok(serde_json::json!({"added":true}))
        } else if command == "torrent_remove_tracker" {
            Ok(serde_json::json!({"removed":true}))
        } else {
            Ok(serde_json::json!({"updated":true}))
        }
    }

    // ---- commands ------------------------------------------------------

    /// Execute a torrent-specific operation while serializing against removal.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    pub fn torrent_command(
        &self,
        id: &str,
        command: &str,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value, DmError> {
        use serde_json::json;
        let store = self.lock_store();
        if self.stopped.load(Ordering::SeqCst)
            && matches!(
                command,
                "torrent_recheck"
                    | "torrent_reannounce"
                    | "torrent_add_tracker"
                    | "torrent_remove_tracker"
                    | "torrent_set_files"
                    | "torrent_set_limits"
                    | "torrent_set_sequential"
                    | "torrent_play"
            )
        {
            return Err(DmError::new("stopped", "Manager is shutting down"));
        }
        let row = store
            .get_download(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", "Torrent download not found"))?;
        if row.source != "torrent" {
            return Err(DmError::new("invalid", "Download is not a torrent"));
        }
        if command == "torrent_stream_stop" {
            if let Some(server) = self
                .stream_server
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                server.revoke_download(id);
            }
            return Ok(json!({"stopped":true}));
        }
        let mut runtime = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        if command == "torrent_play" {
            // Play is an explicit user start: it opens a stopped
            // torrent (paused, verified) instead of requiring the
            // user to resume first and find the file again.
            return self.torrent_play(&store, &row, &mut runtime, payload);
        }
        if !runtime.jobs.contains_key(id) {
            if command == "torrent_recheck"
                && matches!(row.state, DownloadState::Paused | DownloadState::Queued)
            {
                // Opening a restart record always begins paused and verifies
                // its contents, so another recheck would be redundant.
                self.ensure_torrent_open_paused(&store, &row, &mut runtime)?;
                return Ok(json!({"rechecking":true}));
            }
            return Self::update_offline_torrent_control(&store, &row, command, payload);
        }
        let backend = runtime.backend.clone().ok_or_else(|| {
            DmError::new(
                "torrent_not_running",
                "Resume the torrent to access its details",
            )
        })?;
        let torrent_id = runtime.jobs.get(id).cloned().ok_or_else(|| {
            DmError::new(
                "torrent_not_running",
                "Resume the torrent to access its details",
            )
        })?;
        match command {
            "torrent_metadata" => Ok(json!(backend
                .metadata(&torrent_id)
                .map_err(torrent_error)?)),
            "torrent_peers" => Ok(json!(backend.peers(&torrent_id).map_err(torrent_error)?)),
            "torrent_trackers" => Ok(json!(backend
                .trackers(&torrent_id)
                .map_err(torrent_error)?)),
            "torrent_pieces" => Ok(json!(backend.pieces(&torrent_id).map_err(torrent_error)?)),
            "torrent_reannounce" => {
                backend.reannounce(&torrent_id).map_err(torrent_error)?;
                Ok(json!({"requested":true}))
            }
            "torrent_recheck" => {
                backend.recheck(&torrent_id).map_err(torrent_error)?;
                Ok(json!({"rechecking":true}))
            }
            "torrent_add_tracker" | "torrent_remove_tracker" => {
                if !matches!(row.state, DownloadState::Paused | DownloadState::Queued)
                    || backend.stats(&torrent_id).map_err(torrent_error)?.state
                        != dm_torrent::TorrentState::Paused
                {
                    return Err(DmError::new(
                        "torrent_not_paused",
                        "Pause the torrent before editing a tracker",
                    ));
                }
                let value = payload
                    .get("url")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| DmError::new("invalid", "Missing tracker URL"))?;
                let original = store
                    .torrent_resume(id)
                    .map_err(|e| e.to_dm_error())?
                    .ok_or_else(|| {
                        DmError::new(
                            "invalid_torrent_record",
                            "Torrent restart record is missing",
                        )
                    })?;
                let (metadata, hash) = dm_torrent::metainfo::validate_with_infohash(
                    &original.metainfo,
                )
                .map_err(|_| {
                    DmError::new(
                        "invalid_torrent_record",
                        "Stored torrent metadata is invalid",
                    )
                })?;
                if original.expected_infohash != Some(hash)
                    || metadata.files.len() != original.priorities.len()
                {
                    return Err(DmError::new(
                        "invalid_torrent_record",
                        "Stored torrent identity or selection is invalid",
                    ));
                }
                let mut updated = original.clone();
                let tracker = if command == "torrent_add_tracker" {
                    let tracker = dm_torrent::rqbit_backend::validate_tracker_addition(
                        &original.metainfo,
                        &original.magnet_trackers,
                        value,
                    )
                    .map_err(torrent_error)?;
                    updated.magnet_trackers.push(tracker.clone());
                    tracker
                } else {
                    let (tracker, metainfo, retained) =
                        dm_torrent::rqbit_backend::prepare_tracker_removal(
                            &original.metainfo,
                            &original.magnet_trackers,
                            value,
                        )
                        .map_err(torrent_error)?;
                    updated.metainfo = metainfo;
                    updated.magnet_trackers = retained;
                    tracker
                };
                // Persist first: a database failure cannot leave an unrecorded
                // live tracker change. A crash here applies the record next start.
                store
                    .save_torrent_resume(id, &updated)
                    .map_err(|e| e.to_dm_error())?;
                let applied = if command == "torrent_add_tracker" {
                    backend.add_tracker(&torrent_id, &tracker)
                } else {
                    backend.remove_tracker(&torrent_id, &tracker)
                };
                if let Err(error) = applied {
                    if store.save_torrent_resume(id, &original).is_err() {
                        runtime.dispatch_blocked = true;
                        self.when_done
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .cancel();
                        return Err(DmError::new("torrent_settings_inconsistent", "Tracker settings could not be restored; restart before dispatching more work"));
                    }
                    return Err(torrent_error(error));
                }
                if command == "torrent_add_tracker" {
                    Ok(json!({"added":true}))
                } else {
                    Ok(json!({"removed":true}))
                }
            }
            "torrent_set_files" => {
                let priorities = torrent_priorities(payload)?;
                let mut record = store
                    .torrent_resume(id)
                    .map_err(|e| e.to_dm_error())?
                    .ok_or_else(|| {
                        DmError::new(
                            "invalid_torrent_record",
                            "Torrent restart record is missing",
                        )
                    })?;
                let previous = backend
                    .metadata(&torrent_id)
                    .map_err(torrent_error)?
                    .ok_or_else(|| {
                        DmError::new("torrent_error", "Torrent metadata is unavailable")
                    })?
                    .files
                    .into_iter()
                    .map(|file| file.priority)
                    .collect::<Vec<_>>();
                if priorities.len() != previous.len()
                    || priorities.iter().all(|p| *p == FilePriority::Skip)
                {
                    return Err(DmError::new("invalid", "Invalid file selection"));
                }
                record.priorities = priorities
                    .iter()
                    .map(|p| match p {
                        FilePriority::Skip => 0,
                        FilePriority::Normal => 1,
                        FilePriority::High => 2,
                    })
                    .collect();
                Self::persist_torrent_control(
                    &mut runtime,
                    &store,
                    id,
                    &record,
                    || backend.set_file_priorities(&torrent_id, &priorities),
                    || backend.set_file_priorities(&torrent_id, &previous),
                )?;
                Ok(json!({"updated":true}))
            }
            "torrent_set_sequential" => {
                let sequential = torrent_sequential(payload)?;
                let mut record = store
                    .torrent_resume(id)
                    .map_err(|e| e.to_dm_error())?
                    .ok_or_else(|| {
                        DmError::new(
                            "invalid_torrent_record",
                            "Torrent restart record is missing",
                        )
                    })?;
                let previous = backend.sequential(&torrent_id).map_err(torrent_error)?;
                record.sequential = sequential;
                Self::persist_torrent_control(
                    &mut runtime,
                    &store,
                    id,
                    &record,
                    || backend.set_sequential(&torrent_id, sequential),
                    || backend.set_sequential(&torrent_id, previous),
                )?;
                Ok(json!({"updated":true}))
            }
            "torrent_set_limits" => {
                let limits = torrent_limits(payload)?;
                let mut record = store
                    .torrent_resume(id)
                    .map_err(|e| e.to_dm_error())?
                    .ok_or_else(|| {
                        DmError::new(
                            "invalid_torrent_record",
                            "Torrent restart record is missing",
                        )
                    })?;
                let previous = backend.torrent_limits(&torrent_id).map_err(torrent_error)?;
                record.download_limit_bps = limits.download_bps;
                record.upload_limit_bps = limits.upload_bps;
                Self::persist_torrent_control(
                    &mut runtime,
                    &store,
                    id,
                    &record,
                    || backend.set_torrent_limits(&torrent_id, limits),
                    || backend.set_torrent_limits(&torrent_id, previous),
                )?;
                Ok(json!({"updated":true}))
            }
            _ => Err(DmError::new("unsupported", "Unknown torrent command")),
        }
    }

    /// The loopback stream endpoint, started on first Play. The
    /// opener resolves (download, file) to a fresh engine stream at
    /// request time, so removing the torrent closes access even if a
    /// URL was copied elsewhere.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn stream_server(&self) -> Result<Arc<crate::torrent_stream::StreamServer>, DmError> {
        let mut slot = self.stream_server.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(server) = slot.as_ref() {
            return Ok(server.clone());
        }
        let weak = self
            .self_arc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| DmError::new("torrent_error", "Streaming is unavailable"))?;
        let opener: crate::torrent_stream::StreamOpener =
            Arc::new(move |download_id: &str, file_index: usize| {
                let manager = weak
                    .upgrade()
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "gone"))?;
                let (backend, torrent_id) = {
                    let runtime = manager.torrents.lock().unwrap_or_else(|e| e.into_inner());
                    match (runtime.backend.clone(), runtime.jobs.get(download_id)) {
                        (Some(backend), Some(id)) => (backend, id.clone()),
                        _ => {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                "torrent is not open",
                            ))
                        }
                    }
                };
                backend
                    .open_file_stream(&torrent_id, file_index)
                    .map(|stream| Box::new(stream) as Box<dyn crate::torrent_stream::StreamReader>)
                    .map_err(|e| std::io::Error::other(e.to_string()))
            });
        let server = crate::torrent_stream::StreamServer::start(opener).map_err(|e| {
            DmError::new(
                "torrent_stream_unavailable",
                format!("Could not start the local streaming server: {e}"),
            )
        })?;
        *slot = Some(server.clone());
        Ok(server)
    }

    /// Play one video/audio file of a torrent before it finishes:
    /// raise its priority, enable sequential downloading, resume the
    /// torrent if the file is incomplete, and return a loopback
    /// capability URL for the built-in player or an external
    /// VLC/mpv handoff. Caller holds the store and runtime locks.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn torrent_play(
        &self,
        store: &Store,
        row: &DownloadRow,
        runtime: &mut TorrentRuntime,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value, DmError> {
        use dm_torrent::streaming::{builtin_player_supported, classify, mime_type, MediaKind};
        use serde_json::json;
        let file_index = payload
            .get("file_index")
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| DmError::new("invalid", "file_index must be an unsigned integer"))?;
        let player = payload
            .get("player")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("builtin");
        if !matches!(player, "builtin" | "external" | "vlc" | "mpv") {
            return Err(DmError::new(
                "invalid",
                "player must be builtin, external, vlc or mpv",
            ));
        }
        let (backend, torrent_id) = self.ensure_torrent_open_paused(store, row, runtime)?;
        let metadata = backend
            .metadata(&torrent_id)
            .map_err(torrent_error)?
            .ok_or_else(|| DmError::new("torrent_error", "Torrent metadata is unavailable"))?;
        let file = metadata
            .files
            .get(file_index)
            .ok_or_else(|| DmError::new("invalid", "That file is not part of this torrent"))?;
        let kind = classify(&file.path)
            .filter(|k| *k != MediaKind::Subtitle)
            .ok_or_else(|| {
                DmError::new(
                    "invalid",
                    "Only video and audio files can be played while downloading",
                )
            })?;
        let subtitle_indexes =
            dm_torrent::streaming::subtitle_siblings(&metadata.files, file_index);

        // Persist the streaming-friendly controls (played file High,
        // its subtitles at least Normal, sequential on) with the
        // same apply/rollback discipline as manual control edits, so
        // a restart keeps downloading in play order.
        let previous: Vec<FilePriority> = metadata.files.iter().map(|f| f.priority).collect();
        let mut priorities = previous.clone();
        priorities[file_index] = FilePriority::High;
        for &sub in &subtitle_indexes {
            if priorities[sub] == FilePriority::Skip {
                priorities[sub] = FilePriority::Normal;
            }
        }
        let previous_sequential = backend.sequential(&torrent_id).map_err(torrent_error)?;
        if priorities != previous || !previous_sequential {
            let mut record = store
                .torrent_resume(&row.id)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| {
                    DmError::new(
                        "invalid_torrent_record",
                        "Torrent restart record is missing",
                    )
                })?;
            if record.priorities.len() != priorities.len() {
                return Err(DmError::new(
                    "invalid_torrent_record",
                    "Stored torrent selection is invalid",
                ));
            }
            record.priorities = priorities
                .iter()
                .map(|p| match p {
                    FilePriority::Skip => 0,
                    FilePriority::Normal => 1,
                    FilePriority::High => 2,
                })
                .collect();
            record.sequential = true;
            let apply_priorities = priorities.clone();
            Self::persist_torrent_control(
                runtime,
                store,
                &row.id,
                &record,
                || {
                    backend.set_file_priorities(&torrent_id, &apply_priorities)?;
                    backend.set_sequential(&torrent_id, true)
                },
                || {
                    backend.set_file_priorities(&torrent_id, &previous)?;
                    backend.set_sequential(&torrent_id, previous_sequential)
                },
            )?;
        }

        // Resume only when playback actually needs more pieces; a
        // completed file plays from disk without restarting the
        // torrent (or disturbing a seeding/paused state).
        let complete = file.downloaded >= file.length;
        if !complete
            && backend.stats(&torrent_id).map_err(torrent_error)?.state == TorrentState::Paused
        {
            backend.resume(&torrent_id).map_err(torrent_error)?;
            if store
                .update_state(&row.id, DownloadState::Downloading)
                .is_err()
            {
                if backend.pause(&torrent_id).is_err() {
                    runtime.dispatch_blocked = true;
                }
                return Err(DmError::new(
                    "torrent_error",
                    "Could not record the torrent as downloading",
                ));
            }
            self.when_done
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .work_started();
        }

        let server = self.stream_server()?;
        let filename = file
            .path
            .last()
            .cloned()
            .unwrap_or_else(|| "file".to_owned());
        let url = server
            .register(
                &row.id,
                file_index,
                &filename,
                mime_type(&file.path),
                crate::torrent_stream::StreamTransform::None,
            )
            .map_err(|e| DmError::new("torrent_stream_unavailable", e.to_string()))?;
        let mut subtitles = Vec::new();
        let mut subtitle_urls = Vec::new();
        for &sub in &subtitle_indexes {
            let sub_file = &metadata.files[sub];
            let sub_name = sub_file
                .path
                .last()
                .cloned()
                .unwrap_or_else(|| "subtitles".to_owned());
            let ext = dm_torrent::streaming::extension(&sub_file.path).unwrap_or_default();
            // .srt is converted to WebVTT so the built-in player's
            // <track> can use it; external players get the same URL
            // (VLC/mpv both accept WebVTT) or the original .ass/.vtt.
            let (mime, transform) = if ext == "srt" {
                (
                    "text/vtt; charset=utf-8",
                    crate::torrent_stream::StreamTransform::SrtToVtt,
                )
            } else {
                (
                    mime_type(&sub_file.path),
                    crate::torrent_stream::StreamTransform::None,
                )
            };
            let sub_url = server
                .register(&row.id, sub, &sub_name, mime, transform)
                .map_err(|e| DmError::new("torrent_stream_unavailable", e.to_string()))?;
            subtitle_urls.push(sub_url.clone());
            subtitles.push(json!({
                "index": sub,
                "filename": sub_name,
                "url": sub_url,
                // What the built-in player can attach as a <track>.
                "builtin_track": ext == "srt" || ext == "vtt",
            }));
        }

        let (launched, launched_player, launch_error) = if player == "builtin" {
            (false, None, None)
        } else {
            let preferred = match player {
                "vlc" => Some(crate::torrent_stream::ExternalPlayer::Vlc),
                "mpv" => Some(crate::torrent_stream::ExternalPlayer::Mpv),
                _ => None,
            };
            match crate::torrent_stream::launch_external(preferred, &url, &subtitle_urls) {
                Ok(used) => (true, Some(used.name()), None),
                // Not a command failure: the URL is still returned so
                // the UI can offer the built-in player / copy URL.
                Err(message) => (false, None, Some(message)),
            }
        };

        Ok(json!({
            "url": url,
            "file_index": file_index,
            "filename": filename,
            "mime": mime_type(&file.path),
            "kind": if kind == MediaKind::Video { "video" } else { "audio" },
            "builtin_supported": builtin_player_supported(&file.path),
            "length": file.length,
            "downloaded": file.downloaded,
            "complete": complete,
            "subtitles": subtitles,
            "player": player,
            "launched": launched,
            "launched_player": launched_player,
            "launch_error": launch_error,
        }))
    }

    /// Adds a download, applying site/rule/default resolution, then pumps.
    pub fn add_download(&self, params: &AddParams) -> Result<DownloadRow, DmError> {
        if !scheme_accepted(&params.url) {
            return Err(DmError::new(
                "unsupported_scheme",
                format!("unsupported URL scheme in {}", params.url),
            )
            .with_hint("Getrix accepts http, https and magnet links"));
        }
        // A25: ftp was accepted here then always failed in the monitor.
        // Reject up front with an accurate error (the experimental
        // ftp-get CLI path is separate).
        if dm_core::url_scheme(&params.url) == "ftp" {
            return Err(DmError::new(
                "unsupported_scheme",
                "ftp downloads are not supported by the download engine",
            )
            .with_hint("use an http/https link, or the experimental dm-cli ftp-get"));
        }
        if let Some(name) = &params.filename {
            if !name.is_empty() {
                validate_filename_component(name)?;
            }
        }
        // A17: explicitly named queue/category must exist (no orphans).
        {
            let store = self.lock_store();
            if let Some(qid) = &params.queue_id {
                let queues = store.list_queues().map_err(|e| e.to_dm_error())?;
                if !queues.iter().any(|q| &q.id == qid) {
                    return Err(DmError::new("invalid", "unknown queue"));
                }
            }
            if let Some(cid) = &params.category_id {
                let cats = store.list_categories().map_err(|e| e.to_dm_error())?;
                if !cats.iter().any(|c| &c.id == cid) {
                    return Err(DmError::new("invalid", "unknown category"));
                }
            }
        }
        // The same URL already moving → surface the existing row instead of
        // creating a twin. Completed/failed/cancelled rows stay re-addable.
        {
            let store = self.lock_store();
            let active = [
                DownloadState::Queued,
                DownloadState::Probing,
                DownloadState::Downloading,
                DownloadState::Paused,
                DownloadState::Merging,
                DownloadState::Verifying,
            ];
            if let Ok(rows) = store.list_downloads(&ListFilter {
                search: Some(params.url.clone()),
                limit: 0,
                ..Default::default()
            }) {
                if let Some(hit) = rows.iter().find(|r| {
                    r.url == params.url
                        && active.contains(&r.state)
                        // An explicitly different target — another file
                        // name or another folder — is a deliberate
                        // second copy, not a double-click duplicate.
                        && !((params.filename.is_some() && params.filename != r.filename)
                            || (params.save_path.is_some()
                                && params.save_path.as_deref()
                                    != Some(r.save_path.as_str())))
                }) {
                    return Err(DmError::new(
                        "duplicate",
                        "This link is already in the download list.",
                    )
                    .with_hint(&hit.id));
                }
            }
        }
        if dm_core::url_scheme(&params.url) == "magnet" {
            #[cfg(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                windows
            ))]
            return self.add_torrent(TorrentSource::Magnet(params.url.clone()), params);
            #[cfg(not(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                windows
            )))]
            return Err(DmError::new(
                "torrent_unavailable",
                "Torrent backend unsupported on this platform",
            ));
        }
        let store = self.lock_store();
        let host = url_host(&params.url);
        let site = store.get_site(&host).map_err(|e| e.to_dm_error())?;
        let rule = store.match_rule(&params.url).map_err(|e| e.to_dm_error())?;

        let category_id = params
            .category_id
            .clone()
            .or_else(|| site.as_ref().and_then(|s| s.category_id.clone()))
            .or_else(|| rule.as_ref().and_then(|r| r.category_id.clone()))
            // IDM-style auto-categorization by file extension when nobody
            // chose a category explicitly.
            .or_else(|| infer_category_for_url(&store, &params.url));
        let queue_id = params
            .queue_id
            .clone()
            .or_else(|| site.as_ref().and_then(|s| s.queue_id.clone()))
            .or_else(|| rule.as_ref().and_then(|r| r.queue_id.clone()));
        let connections = params
            .connections
            .or_else(|| site.as_ref().and_then(|s| s.connections))
            .or_else(|| rule.as_ref().and_then(|r| r.connections))
            .unwrap_or_else(|| store.default_connections().unwrap_or(4));
        let speed_limit_bps = params
            .speed_limit_bps
            .or_else(|| site.as_ref().and_then(|s| s.speed_limit_bps))
            .or_else(|| rule.as_ref().and_then(|r| r.speed_limit_bps))
            .unwrap_or(0);
        let referer = params
            .referer
            .clone()
            .or_else(|| site.as_ref().and_then(|s| s.referer.clone()));

        // Save path: explicit > category's folder (its own path, else an
        // IDM-style `<default>/<Category>` subfolder) > configured default.
        let save_path = match &params.save_path {
            Some(p) => p.clone(),
            None => {
                let mut found = None;
                if let Some(cat_id) = &category_id {
                    if let Ok(cats) = store.list_categories() {
                        found = cats.iter().find(|c| &c.id == cat_id).map(|c| {
                            c.save_path
                                .clone()
                                .unwrap_or_else(|| category_subfolder(&store, &c.name))
                        });
                    }
                }
                found.unwrap_or_else(|| {
                    crate::normalize_save_path(store.default_save_path().ok())
                        .unwrap_or_else(crate::default_download_dir)
                })
            }
        };

        // Headers: explicit params win; a site's configured User-Agent is
        // added when the caller did not supply one.
        let mut headers: Vec<(String, String)> = params.headers.clone().unwrap_or_default();
        if let Some(ua) = site.as_ref().and_then(|s| s.user_agent.clone()) {
            if !ua.is_empty()
                && !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
            {
                headers.push(("User-Agent".to_owned(), ua));
            }
        }
        let headers_json = if headers.is_empty() {
            None
        } else {
            let map: serde_json::Map<String, serde_json::Value> = headers
                .into_iter()
                .map(|(k, v)| (k, serde_json::Value::String(v)))
                .collect();
            Some(serde_json::Value::Object(map).to_string())
        };

        let mut nd = NewDownload::direct(&params.url, save_path);
        nd.queue_id = queue_id;
        nd.category_id = category_id;
        nd.filename = params.filename.clone();
        nd.referer = referer;
        nd.headers_json = headers_json;
        nd.priority = params.priority.unwrap_or(0);
        nd.connections = connections.clamp(1, 32);
        nd.speed_limit_bps = speed_limit_bps.max(0);
        nd.private = params.private;
        let row = store.insert_download(&nd).map_err(|e| e.to_dm_error())?;
        self.when_done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .work_started();
        drop(store);
        self.pump();
        self.get_row(&row.id)
    }

    /// Inject a real backend (for an isolated local swarm or embedding).
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    pub fn shared_with_torrent_backend(store: Store, backend: RqbitBackend) -> Arc<Self> {
        let manager = Self::shared(store);
        manager
            .torrents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .backend = Some(Arc::new(backend));
        manager
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn torrent_network_settings(store: &Store) -> (u16, bool, Option<String>) {
        let port = store
            .get_setting("torrent_listen_port")
            .ok()
            .flatten()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let dht = store
            .get_setting("torrent_dht_enabled")
            .ok()
            .flatten()
            .map(|value| value != "0")
            .unwrap_or(true);
        // Invalid stored proxy: pass it through raw so backend
        // creation fails closed with a clear error instead of
        // silently connecting directly.
        let proxy = match crate::configured_proxy(store) {
            Ok(proxy) => proxy,
            Err(_) => store.get_setting("proxy_url").ok().flatten(),
        };
        (port, dht, proxy)
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn torrent_backend(&self) -> Result<Arc<RqbitBackend>, DmError> {
        let (port, dht, proxy) =
            Self::torrent_network_settings(&self.store.lock().unwrap_or_else(|e| e.into_inner()));
        let mut runtime = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        if runtime.backend.is_none() {
            let budget = Arc::new(crate::torrent_budget::SharedTorrentDownloadBudget(
                self.global_bandwidth.clone(),
            ));
            runtime.backend = Some(Arc::new(
                RqbitBackend::with_network_options_and_proxy(
                    Vec::new(),
                    Some(budget),
                    port,
                    dht,
                    proxy,
                )
                .map_err(torrent_error)?,
            ));
        }
        runtime
            .backend
            .clone()
            .ok_or_else(|| DmError::new("torrent_error", "Torrent backend unavailable"))
    }

    /// Resolve magnet metadata without creating a download or payload files.
    /// This contacts trackers/peers and may take up to the backend timeout.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    pub fn resolve_magnet_preview(
        &self,
        magnet: &str,
    ) -> Result<dm_torrent::TorrentMetadata, DmError> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(DmError::new("stopped", "Manager is shutting down"));
        }
        let backend = self.torrent_backend()?;
        let preview = backend
            .resolve(TorrentSource::Magnet(magnet.to_owned()))
            .map_err(torrent_error)?;
        Ok(preview.metadata().clone())
    }

    /// Create a real torrent job. The supplied save path is a parent folder;
    /// the backend creates a unique fresh child directory for this job.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    pub fn add_torrent(
        &self,
        source: TorrentSource,
        params: &AddParams,
    ) -> Result<DownloadRow, DmError> {
        // iOS App Store flavor: torrent removed (Guideline 5.2.3
        // illegal file sharing). Compile-time gate, no UI toggle.
        #[cfg(feature = "ios-safe")]
        {
            let _ = (&source, params);
            return Err(DmError::new(
                "unsupported",
                "Torrents aren't available in the iOS version of Getrix. Direct file links still work.",
            ));
        }
        if self.stopped.load(Ordering::SeqCst) {
            return Err(DmError::new("stopped", "Manager is shutting down"));
        }
        let limits = params.torrent_limits.unwrap_or_default();
        if limits.download_bps > 1_000_000_000 || limits.upload_bps > 1_000_000_000 {
            return Err(DmError::new(
                "invalid",
                "Torrent speed limits must not exceed 1000000000 bytes per second",
            ));
        }
        // A31: validate every local input before any network resolve.
        if let Some(path) = &params.save_path {
            if path.is_empty() || path.len() > 4096 || path.chars().any(|c| c.is_control()) {
                return Err(DmError::new("invalid", "save_path is invalid"));
            }
        }
        if params
            .torrent_file_priorities
            .as_ref()
            .is_some_and(|p| p.len() > 100_000)
        {
            return Err(DmError::new("invalid", "too many file priorities"));
        }
        {
            let store = self.lock_store();
            if let Some(qid) = &params.queue_id {
                let queues = store.list_queues().map_err(|e| e.to_dm_error())?;
                if !queues.iter().any(|q| &q.id == qid) {
                    return Err(DmError::new("invalid", "unknown queue"));
                }
            }
            if let Some(cid) = &params.category_id {
                let cats = store.list_categories().map_err(|e| e.to_dm_error())?;
                if !cats.iter().any(|c| &c.id == cid) {
                    return Err(DmError::new("invalid", "unknown category"));
                }
            }
            // A31: same active magnet twice is a duplicate, matching
            // the add_download path (which torrent_add_magnet bypassed).
            if let TorrentSource::Magnet(uri) = &source {
                if let Ok(rows) = store.list_downloads(&ListFilter {
                    search: Some(uri.clone()),
                    limit: 0,
                    ..Default::default()
                }) {
                    let active = [
                        DownloadState::Queued,
                        DownloadState::Probing,
                        DownloadState::Downloading,
                        DownloadState::Paused,
                        DownloadState::Merging,
                        DownloadState::Verifying,
                    ];
                    if let Some(hit) = rows
                        .iter()
                        .find(|r| &r.url == uri && active.contains(&r.state))
                    {
                        return Err(DmError::new(
                            "duplicate",
                            "This link is already in the download list.",
                        )
                        .with_hint(&hit.id));
                    }
                }
            }
        }
        let backend = self.torrent_backend()?;
        let original = match &source {
            TorrentSource::Magnet(uri) => Some(uri.clone()),
            TorrentSource::Metainfo(_) => None,
        };
        let resolved = backend.resolve(source).map_err(torrent_error)?;
        let metadata = resolved.metadata().clone();
        let priorities = params
            .torrent_file_priorities
            .clone()
            .unwrap_or_else(|| vec![FilePriority::Normal; metadata.files.len()]);
        if priorities.len() != metadata.files.len()
            || priorities
                .iter()
                .all(|priority| *priority == FilePriority::Skip)
        {
            return Err(DmError::new(
                "invalid",
                "Priorities must match torrent files and select at least one file",
            ));
        }
        let sequential = params.torrent_sequential;
        let store = self.lock_store();
        if self.stopped.load(Ordering::SeqCst) {
            return Err(DmError::new("stopped", "Manager is shutting down"));
        }
        let parent = match &params.save_path {
            Some(path) => path.clone(),
            None => {
                // Category folder: its own path, else an IDM-style
                // `<default>/<Category>` subfolder; no category → default.
                let category_path = match &params.category_id {
                    Some(id) => store
                        .list_categories()
                        .map_err(|e| e.to_dm_error())?
                        .into_iter()
                        .find(|category| &category.id == id)
                        .map(|category| {
                            category
                                .save_path
                                .unwrap_or_else(|| category_subfolder(&store, &category.name))
                        }),
                    None => None,
                };
                match category_path {
                    Some(path) => path,
                    None => {
                        let p = store.default_save_path().map_err(|e| e.to_dm_error())?;
                        crate::normalize_save_path(Some(p))
                            .unwrap_or_else(crate::default_download_dir)
                    }
                }
            }
        };
        let folder = PathBuf::from(parent).join(dm_store::new_id("torrent"));
        let save = folder
            .to_str()
            .ok_or_else(|| DmError::new("invalid_path", "Destination is not valid UTF-8"))?;
        let url = original.unwrap_or_else(|| {
            format!(
                "torrent:{}",
                metadata
                    .infohash_v1
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            )
        });
        let mut input = NewDownload::direct(url, save);
        input.source = "torrent".into();
        input.filename = Some(metadata.name.clone());
        input.queue_id = params.queue_id.clone();
        input.category_id = params.category_id.clone();
        input.private = params.private;
        let queue_id = match &input.queue_id {
            Some(id) => id.clone(),
            None => store.default_queue_id().map_err(|e| e.to_dm_error())?,
        };
        let queue_budget = Arc::new(crate::torrent_budget::SharedTorrentDownloadBudget(
            self.torrent_queue_budget(&store, &queue_id)?,
        ));
        let row = crate::torrent_records::stage_record(
            &store,
            &input,
            &resolved,
            &priorities,
            limits,
            sequential,
        )?;
        let mut runtime = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        let id = match backend.add_resolved_configured(
            resolved,
            TorrentAddOptions {
                save_path: folder,
                paused: true,
            },
            &priorities,
            limits,
            sequential,
            Some(queue_budget),
        ) {
            Ok(id) => id,
            Err(error) => {
                let _ = store.delete_download(&row.id);
                return Err(torrent_error(error));
            }
        };
        // Finish the fallible staging writes before queueing. If cleanup fails,
        // retain the paused job and row so it is not orphaned from the manager.
        let staged = store
            .update_progress(&row.id, 0, i64::try_from(metadata.total_size).ok())
            .map_err(|e| e.to_dm_error())
            .and_then(|()| {
                if params.torrent_start_paused {
                    Ok(())
                } else {
                    match store.queue_torrent(&row.id, row.generation) {
                        Ok(Some(_)) => Ok(()),
                        Err(error) => Err(error.to_dm_error()),
                        Ok(None) => Err(DmError::new("conflict", "Torrent changed while queueing")),
                    }
                }
            });
        if let Err(error) = staged {
            if backend.remove(&id, false).is_ok() {
                let _ = store.delete_download(&row.id);
            } else {
                runtime.jobs.insert(row.id.clone(), id);
            }
            return Err(error);
        }
        runtime.jobs.insert(row.id.clone(), id);
        self.when_done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .work_started();
        drop(runtime);
        drop(store);
        self.pump();
        self.get_row(&row.id)
    }

    /// Add live stats to serialized rows without changing direct-download schema.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    pub fn snapshot_downloads(&self, rows: &[DownloadRow]) -> Vec<serde_json::Value> {
        let runtime = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        rows.iter()
            .map(|row| {
                let mut value = serde_json::to_value(row).unwrap_or_default();
                redact_row_secrets(&mut value);
                if let (Some(backend), Some(id)) = (&runtime.backend, runtime.jobs.get(&row.id)) {
                    if let Ok(stats) = backend.stats(id) {
                        value["downloaded"] = serde_json::json!(stats.downloaded);
                        value["torrent"] = serde_json::json!(stats);
                        value["state"] = serde_json::json!(match stats.state {
                            _ if row.state == DownloadState::Queued => "queued",
                            _ if row.state == DownloadState::Failed => "failed",
                            TorrentState::Checking if row.state == DownloadState::Paused =>
                                "paused",
                            TorrentState::FetchingMetadata | TorrentState::Checking => "probing",
                            TorrentState::Downloading => "downloading",
                            TorrentState::Seeding => "completed",
                            TorrentState::Paused => "paused",
                            TorrentState::Error => "failed",
                        });
                    }
                }
                value
            })
            .collect()
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    pub fn snapshot_downloads(&self, rows: &[DownloadRow]) -> Vec<serde_json::Value> {
        rows.iter()
            .map(|r| {
                let mut value = serde_json::to_value(r).unwrap_or_default();
                redact_row_secrets(&mut value);
                value
            })
            .collect()
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn torrent_pause(&self, store: &Store, row: &DownloadRow) -> Result<DownloadRow, DmError> {
        if row.state == DownloadState::Paused {
            return Ok(row.clone());
        }
        let runtime = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(backend), Some(id)) = (&runtime.backend, runtime.jobs.get(&row.id)) {
            if backend.stats(id).map_err(torrent_error)?.state != TorrentState::Paused {
                backend.pause(id).map_err(torrent_error)?;
            }
            if let Ok(stats) = backend.stats(id) {
                store
                    .update_progress(
                        &row.id,
                        i64::try_from(stats.downloaded).unwrap_or(i64::MAX),
                        None,
                    )
                    .map_err(|e| e.to_dm_error())?;
            }
        }
        store
            .update_state(&row.id, DownloadState::Paused)
            .map_err(|e| e.to_dm_error())
    }

    // Caller owns the store and runtime locks. No peers are contacted before
    // explicit queue dispatch; reopening always verifies on-disk pieces.
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn ensure_torrent_open_paused(
        &self,
        store: &Store,
        row: &DownloadRow,
        runtime: &mut TorrentRuntime,
    ) -> Result<(Arc<RqbitBackend>, String), DmError> {
        let budget = Arc::new(crate::torrent_budget::SharedTorrentDownloadBudget(
            self.torrent_queue_budget(store, &row.queue_id)?,
        ));
        if runtime.backend.is_none() {
            let budget = Arc::new(crate::torrent_budget::SharedTorrentDownloadBudget(
                self.global_bandwidth.clone(),
            ));
            let (port, dht, proxy) = Self::torrent_network_settings(store);
            runtime.backend = Some(Arc::new(
                RqbitBackend::with_network_options_and_proxy(
                    Vec::new(),
                    Some(budget),
                    port,
                    dht,
                    proxy,
                )
                .map_err(torrent_error)?,
            ));
        }
        let backend = runtime
            .backend
            .clone()
            .ok_or_else(|| DmError::new("torrent_error", "Torrent backend unavailable"))?;
        let id = if let Some(id) = runtime.jobs.get(&row.id) {
            id.clone()
        } else {
            let id = crate::torrent_records::restore_paused_with_budget(
                store,
                &backend,
                &row.id,
                Some(budget),
            )?;
            runtime.jobs.insert(row.id.clone(), id.clone());
            id
        };
        Ok((backend, id))
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    fn torrent_resume(&self, store: &Store, row: &DownloadRow) -> Result<DownloadRow, DmError> {
        // The caller owns the store lock and serializes lifecycle changes.
        if row.state == DownloadState::Downloading
            && self
                .torrents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .jobs
                .contains_key(&row.id)
        {
            return Ok(row.clone());
        }
        let mut runtime = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
        let (backend, id) = self.ensure_torrent_open_paused(store, row, &mut runtime)?;
        if let Err(error) = backend.resume(&id) {
            // An unsuccessful start may have partially changed engine state.
            // Only release a slot if pause is confirmed or it is already paused.
            if backend.pause(&id).is_err()
                && !matches!(backend.stats(&id), Ok(stats) if stats.state == TorrentState::Paused)
            {
                runtime.dispatch_blocked = true;
            }
            return Err(torrent_error(error));
        }
        match store.update_state(&row.id, DownloadState::Downloading) {
            Ok(updated) => Ok(updated),
            Err(error) => {
                if backend.pause(&id).is_err() {
                    runtime.dispatch_blocked = true;
                }
                Err(error.to_dm_error())
            }
        }
    }

    /// Fetches a row or a typed not-found error.
    pub fn get_row(&self, id: &str) -> Result<DownloadRow, DmError> {
        self.lock_store()
            .get_download(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))
    }

    /// Pauses a download (running downloads stop after persisting).
    pub fn pause(&self, id: &str) -> Result<DownloadRow, DmError> {
        let store = self.lock_store();
        let row = store
            .get_download(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))?;
        #[cfg(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            windows
        ))]
        if row.source == "torrent" {
            let paused = self.torrent_pause(&store, &row)?;
            drop(store);
            self.pump();
            return Ok(paused);
        }
        // Hold the store lock through signaling or the idle transition, so the
        // monitor cannot finalize between checking the run and the request.
        let running = matches!(
            row.state,
            DownloadState::Probing | DownloadState::Downloading
        ) && self
            .signal(&store, id, StopIntent::UserPause)
            .map_err(|e| e.to_dm_error())?;
        if !running
            && matches!(
                row.state,
                DownloadState::Probing | DownloadState::Downloading
            )
        {
            return Err(DmError::new("recovery_required", "The download stopped without a confirmed database handoff; recover it before changing its state"));
        }
        if !running {
            if row.state == DownloadState::Paused
                && row.pause_reason == dm_store::PauseReason::Scheduler
            {
                store
                    .compare_and_set_download_state(
                        id,
                        row.generation,
                        DownloadState::Paused,
                        dm_store::PauseReason::User,
                        row.manual_start,
                    )
                    .map_err(|e| e.to_dm_error())?;
            } else if row.state != DownloadState::Paused {
                store
                    .update_state(id, DownloadState::Paused)
                    .map_err(|e| e.to_dm_error())?;
            }
        }
        store
            .get_download(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))
    }

    /// Cancels a download (running downloads stop after persisting).
    pub fn cancel(&self, id: &str) -> Result<DownloadRow, DmError> {
        let store = self.lock_store();
        let row = store
            .get_download(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))?;
        if row.source == "torrent" {
            return Err(DmError::new(
                "torrent_unsupported",
                "Pause or remove torrents instead of cancelling",
            ));
        }
        let running = matches!(
            row.state,
            DownloadState::Probing | DownloadState::Downloading
        ) && self
            .signal(&store, id, StopIntent::UserCancel)
            .map_err(|e| e.to_dm_error())?;
        if !running
            && matches!(
                row.state,
                DownloadState::Probing | DownloadState::Downloading
            )
        {
            return Err(DmError::new("recovery_required", "The download stopped without a confirmed database handoff; recover it before changing its state"));
        }
        if row
            .error
            .as_ref()
            .is_some_and(|e| e.code == "completion_unconfirmed")
        {
            return Err(DmError::new("completion_unconfirmed", "Inspect the publication artifacts before retrying; cancellation cannot confirm the outcome"));
        }
        if !running && row.state != DownloadState::Cancelled {
            store
                .update_state(id, DownloadState::Cancelled)
                .map_err(|e| e.to_dm_error())?;
        }
        self.when_done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
        store
            .get_download(id)
            .map_err(|e| e.to_dm_error())?
            .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))
    }

    // Caller holds the store lock when the row can be finalized or removed.
    fn signal(&self, store: &Store, id: &str, intent: StopIntent) -> Result<bool, StoreError> {
        let ctl = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned();
        if let Some(ctl) = ctl {
            let row = store
                .get_download(id)?
                .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
            let durable = match intent {
                StopIntent::UserPause => dm_store::PendingStop::UserPause,
                StopIntent::UserCancel => dm_store::PendingStop::UserCancel,
                StopIntent::SchedulerPause => dm_store::PendingStop::SchedulerPause,
            };
            store
                .compare_and_set_pending_stop(id, row.generation, durable)?
                .ok_or_else(|| StoreError::Invalid("stale stop request".into()))?;
            let mut pending = ctl.intent.lock().unwrap_or_else(|e| e.into_inner());
            match intent {
                StopIntent::UserPause => pending.request_user_pause(),
                StopIntent::UserCancel => pending.request_user_cancel(),
                StopIntent::SchedulerPause => pending.request_scheduler_pause(),
            }
            ctl.cancel.store(true, Ordering::SeqCst);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Resumes (or retries) a paused/failed/cancelled download.
    pub fn resume(&self, id: &str) -> Result<DownloadRow, DmError> {
        {
            let store = self.lock_store();
            if self.stopped.load(Ordering::SeqCst) {
                return Err(DmError::new("stopped", "Manager is shutting down"));
            }
            let row = store
                .get_download(id)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))?;
            if row.source == "torrent" {
                #[cfg(any(
                    target_os = "linux",
                    target_os = "macos",
                    target_os = "android",
                    windows
                ))]
                {
                    if row.state == DownloadState::Paused {
                        store
                            .queue_torrent(&row.id, row.generation)
                            .map_err(|e| e.to_dm_error())?
                            .ok_or_else(|| {
                                DmError::new("conflict", "Torrent changed while resuming")
                            })?;
                    } else if row.state == DownloadState::Failed {
                        store
                            .queue_user_retry(&row.id, row.generation)
                            .map_err(|e| e.to_dm_error())?
                            .ok_or_else(|| {
                                DmError::new("conflict", "Torrent changed while retrying")
                            })?;
                    } else if row.state != DownloadState::Queued
                        && row.state != DownloadState::Downloading
                    {
                        return Err(DmError::new(
                            "invalid",
                            "Torrent cannot be resumed in its current state",
                        ));
                    }
                    if matches!(row.state, DownloadState::Paused | DownloadState::Failed) {
                        self.when_done
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .work_started();
                    }
                    drop(store);
                    self.pump();
                    return self.get_row(id);
                }
                #[cfg(not(any(
                    target_os = "linux",
                    target_os = "macos",
                    target_os = "android",
                    windows
                )))]
                return Err(DmError::new(
                    "torrent_unavailable",
                    "Torrent backend unsupported on this platform",
                ));
            }
            match row.state {
                DownloadState::Paused | DownloadState::Failed | DownloadState::Cancelled => {
                    store
                        .queue_user_retry(id, row.generation)
                        .map_err(|e| e.to_dm_error())?
                        .ok_or_else(|| {
                            DmError::new("conflict", "Download changed while retrying")
                        })?;
                    self.when_done
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .work_started();
                }
                DownloadState::Probing | DownloadState::Downloading => {
                    match self
                        .running
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(id)
                    {
                        None => {
                            return Err(DmError::new(
                                "recovery_required",
                                "Recover the interrupted download before resuming",
                            ))
                        }
                        Some(ctl) if ctl.cancel.load(Ordering::SeqCst) => {
                            return Err(DmError::new(
                                "stop_pending",
                                "Wait for the download to stop before resuming",
                            ))
                        }
                        Some(_) => {}
                    }
                }
                DownloadState::Queued => {}
                DownloadState::Completed | DownloadState::Merging | DownloadState::Verifying => {
                    return Err(StoreError::InvalidTransition {
                        from: row.state.as_str().to_owned(),
                        to: "queued".to_owned(),
                    }
                    .to_dm_error());
                }
            }
        }
        self.pump();
        self.get_row(id)
    }

    /// Refresh-address: point a direct download at a fresh URL
    /// (expired signed link), keeping downloaded segments so the
    /// engine resumes where it left off. Failed/paused/cancelled
    /// rows are re-queued via the normal resume path; queued rows
    /// just swap URL. Active/completed/torrent rows are rejected —
    /// never yank a live engine onto a new origin.
    pub fn refresh_address(&self, id: &str, url: &str) -> Result<DownloadRow, DmError> {
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            return Err(DmError::new(
                "unsupported_scheme",
                "refresh address must be an http/https URL",
            ));
        }
        let row = self.get_row(id)?;
        if row.source != "direct" {
            return Err(DmError::new(
                "invalid",
                "refresh address is only available for direct downloads",
            ));
        }
        match row.state {
            DownloadState::Queued
            | DownloadState::Paused
            | DownloadState::Failed
            | DownloadState::Cancelled => {}
            state => {
                return Err(DmError::new(
                    "invalid_transition",
                    format!(
                        "cannot refresh the address of a {} download",
                        state.as_str()
                    ),
                ));
            }
        }
        let stopped = matches!(
            row.state,
            DownloadState::Paused | DownloadState::Failed | DownloadState::Cancelled
        );
        {
            let store = self.lock_store();
            store.update_url(id, url).map_err(|e| e.to_dm_error())?;
        }
        if stopped {
            // queue_user_retry clears the old error and pumps.
            self.resume(id)
        } else {
            self.pump();
            self.get_row(id)
        }
    }

    /// Removes a download row (and optionally its files from disk).
    pub fn remove(&self, id: &str, delete_file: bool) -> Result<(), DmError> {
        // Removing an ACTIVE download stops it first and waits
        // (bounded) for the engine to hand off, instead of failing
        // with stop_pending — the phone showed that as an ugly
        // "1 removal could not be confirmed" toast and the entry
        // stayed. A stale active row with no running engine (crash
        // leftovers) is simply removed below.
        {
            let active = {
                let store = self.lock_store();
                matches!(
                    store.get_download(id).map_err(|e| e.to_dm_error())?,
                    Some(row) if row.source != "torrent"
                        && matches!(
                            row.state,
                            DownloadState::Probing | DownloadState::Downloading
                        )
                ) && self
                    .running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(id)
            };
            if active {
                // Signal cancel; ignore a racing state change.
                let _ = self.cancel(id);
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline
                    && self
                        .running
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains_key(id)
                {
                    std::thread::sleep(Duration::from_millis(50));
                }
                if self
                    .running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(id)
                {
                    return Err(DmError::new(
                        "stop_pending",
                        "Still stopping — try Remove again in a moment",
                    ));
                }
            }
        }
        // Never retire the row or unlink paths while the engine may be
        // publishing, or while a failed handoff leaves an active row behind.
        let row = {
            let store = self.lock_store();
            let row = store
                .get_download(id)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))?;
            if row.source == "torrent" {
                #[cfg(any(
                    target_os = "linux",
                    target_os = "macos",
                    target_os = "android",
                    windows
                ))]
                {
                    let mut runtime = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
                    if let (Some(backend), Some(torrent_id)) =
                        (runtime.backend.clone(), runtime.jobs.get(id).cloned())
                    {
                        // Deletion is intentionally best effort. If it fails,
                        // stop managing the torrent and leave leftovers alone.
                        if let Err(error) = backend.remove(&torrent_id, delete_file) {
                            if !delete_file {
                                return Err(torrent_error(error));
                            }
                            // Only ignore the file-cleanup failure if the backend
                            // can confirm that the torrent is no longer managed.
                            backend.remove(&torrent_id, false).map_err(torrent_error)?;
                        }
                        runtime.jobs.remove(id);
                    }
                    // Playback capability URLs die with the torrent.
                    if let Some(server) = self
                        .stream_server
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                    {
                        server.revoke_download(id);
                    }
                }
                store.delete_download(id).map_err(|e| e.to_dm_error())?;
                self.when_done
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .cancel();
                drop(store);
                self.pump();
                return Ok(());
            }
            // Only a live engine blocks removal (active downloads
            // were cancelled + awaited above; a stale Probing/
            // Downloading row with no engine is crash leftovers
            // and must be removable).
            if self
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(id)
            {
                return Err(DmError::new(
                    "stop_pending",
                    "Still stopping — try Remove again in a moment",
                ));
            }
            if row
                .error
                .as_ref()
                .is_some_and(|e| e.code == "completion_unconfirmed")
            {
                return Err(DmError::new("completion_unconfirmed", "Inspect publication artifacts before retrying; removal cannot confirm the outcome"));
            }
            store.delete_download(id).map_err(|e| e.to_dm_error())?;
            self.when_done
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel();
            row
        };
        if delete_file {
            if let Some(filename) = &row.filename {
                // A02: never join an unvalidated stored filename.
                let Some(dest) = safe_delete_path(&row.save_path, filename) else {
                    self.pump();
                    return Ok(());
                };
                let _ = std::fs::remove_file(&dest);
                let mut part_os = dest.into_os_string();
                part_os.push(".part");
                let part = PathBuf::from(part_os);
                let _ = std::fs::remove_file(Sidecar::sidecar_path(&part));
                let _ = std::fs::remove_file(&part);
            }
        }
        self.pump();
        Ok(())
    }

    /// Graceful shutdown: pause everything running and join monitors.
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Synchronize with lifecycle commands, and pause managed torrents.
        {
            let store = self.lock_store();
            #[cfg(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                windows
            ))]
            {
                let runtime = self.torrents.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(backend) = &runtime.backend {
                    let jobs = runtime
                        .jobs
                        .iter()
                        .filter_map(|(id, torrent_id)| match store.get_download(id) {
                            Ok(Some(row)) if row.state == DownloadState::Downloading => {
                                Some((row, torrent_id.clone()))
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    let ids = jobs.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>();
                    if let Ok(results) = backend.pause_many(&ids) {
                        for ((row, id), result) in jobs.into_iter().zip(results) {
                            if result.is_err() {
                                continue;
                            }
                            if let Ok(stats) = backend.stats(&id) {
                                if store
                                    .update_progress(
                                        &row.id,
                                        i64::try_from(stats.downloaded).unwrap_or(i64::MAX),
                                        None,
                                    )
                                    .is_err()
                                {
                                    continue;
                                }
                            }
                            let _ = store.update_state(&row.id, DownloadState::Paused);
                        }
                    }
                }
            }
        }
        let ctls: Vec<(String, Arc<RunCtl>)> = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(id, ctl)| (id.clone(), ctl.clone()))
            .collect();
        for (_, ctl) in &ctls {
            let mut intent = ctl.intent.lock().unwrap_or_else(|e| e.into_inner());
            if intent.current().is_none() {
                intent.request_user_pause();
            }
            ctl.cancel.store(true, Ordering::SeqCst);
        }
        for (_, ctl) in &ctls {
            if let Some(join) = ctl.join.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = join.join();
            }
        }
    }
}

// Evaluate the current wall clock, never elapsed time: missed windows are not replayed.
fn local_week_minute(local: &jiff::ZonedDateTime) -> u16 {
    local.weekday().to_monday_zero_offset() as u16 * 1440
        + local.hour() as u16 * 60
        + local.minute() as u16
}

// Overlaps in the same scope are rejected on write. None means use the
// saved manual baseline; Some(0) is an explicit unlimited profile.
fn active_bandwidth_rate(
    rows: &[dm_store::BandwidthWindow],
    queue: Option<&str>,
    minute: u16,
) -> Option<u64> {
    rows.iter()
        .find(|r| {
            r.enabled
                && r.queue_id.as_deref() == queue
                && r.window.contains(minute).unwrap_or(false)
        })
        .map(|r| r.speed_limit_bps.max(0) as u64)
}

// Enabled windows in each scope form a union. Global and queue scopes
// intersect; an absent scope imposes no restriction.
fn schedule_allows(rows: &[dm_store::ScheduleWindowRow], queue_id: &str, minute: u16) -> bool {
    let scope_allows = |scope: Option<&str>| {
        let mut found = false;
        let mut active = false;
        for row in rows
            .iter()
            .filter(|r| r.enabled && r.queue_id.as_deref() == scope)
        {
            found = true;
            active |= row.window.contains(minute).unwrap_or(false);
        }
        !found || active
    };
    scope_allows(None) && scope_allows(Some(queue_id))
}

/// Parameters for `add_download` (docs/02 section 7).
#[derive(Debug, Clone, Default)]
pub struct AddParams {
    /// URL to download.
    pub url: String,
    /// Destination directory override.
    pub save_path: Option<String>,
    /// File name override.
    pub filename: Option<String>,
    /// Category override.
    pub category_id: Option<String>,
    /// Queue override.
    pub queue_id: Option<String>,
    /// Connections override.
    pub connections: Option<i64>,
    /// Speed limit override (bytes/sec).
    pub speed_limit_bps: Option<i64>,
    /// Priority (higher first).
    pub priority: Option<i64>,
    /// Optional torrent file priorities, installed before any piece requests.
    pub torrent_file_priorities: Option<Vec<dm_torrent::FilePriority>>,
    /// Initial per-torrent payload limits; zero means unlimited.
    pub torrent_limits: Option<dm_torrent::TorrentLimits>,
    /// Prefer sequential requests from the start.
    pub torrent_sequential: bool,
    /// Keep the newly added torrent paused until the user resumes it.
    pub torrent_start_paused: bool,
    /// Referer override.
    pub referer: Option<String>,
    /// Extra request headers (Cookie, User-Agent, ...), forwarded by the
    /// browser extensions for this download only (docs/05 section 4).
    /// Stored in `headers_json`; never logged.
    pub headers: Option<Vec<(String, String)>>,
    /// Private-mode download: excluded from history and non-desktop
    /// listings; the file is kept on completion.
    pub private: bool,
}

/// A02/A03: a caller-supplied filename must be exactly one path
/// component — no separators, no absolute/drive/UNC forms, no `.`/`..`,
/// no control characters, bounded length. (The monitor additionally
/// sanitizes the probed name before anything is written.)
pub(crate) fn validate_filename_component(name: &str) -> Result<(), DmError> {
    let invalid = || {
        DmError::new(
            "invalid",
            "filename must be a single file name without path separators",
        )
    };
    if name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.chars().any(|c| c.is_control())
        // Windows drive / ADS forms (`C:file`, `file:stream`).
        || name.contains(':')
    {
        return Err(invalid());
    }
    // Reserved/trailing-dot/leading-dot names are not rejected here:
    // the monitor sanitizes them before writing, and safe_delete_path
    // refuses to unlink anything whose stored form is not already
    // the sanitized form.
    Ok(())
}

/// A02: the only path `remove{delete_file}` may unlink. Refuses when
/// the stored filename is not already a safe single component equal
/// to its sanitized form (legacy/malicious rows), so a stored
/// `../../victim` can never resolve outside `save_path`.
fn safe_delete_path(save_path: &str, filename: &str) -> Option<PathBuf> {
    validate_filename_component(filename).ok()?;
    if dm_engine::util::sanitize_filename(filename) != filename {
        return None;
    }
    let dest = PathBuf::from(save_path).join(filename);
    // Lexical containment re-check (join with a validated single
    // component cannot escape, but keep the invariant explicit).
    if dest.parent() != Some(std::path::Path::new(save_path)) && !save_path.is_empty() {
        // `save_path` may carry a trailing separator; compare after
        // trimming it rather than rejecting a legitimate row.
        let trimmed = save_path.trim_end_matches(['/', '\\']);
        if dest.parent() != Some(std::path::Path::new(trimmed)) {
            return None;
        }
    }
    Some(dest)
}

/// A06: header values (Cookie/Authorization/…) never leave in a row
/// payload; names are kept for the desktop details view.
fn redact_row_secrets(value: &mut serde_json::Value) {
    if let Some(map) = value.as_object_mut() {
        if let Some(raw) = map.get("headers_json").and_then(|v| v.as_str()) {
            let names: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw)
                    .map(|m| {
                        m.into_iter()
                            .map(|(k, _)| k)
                            .map(|k| (k, serde_json::json!("[redacted]")))
                            .collect()
                    })
                    .unwrap_or_default();
            map.insert(
                "headers_json".into(),
                serde_json::json!(serde_json::Value::Object(names).to_string()),
            );
        }
        if map.get("cookies_ref").is_some_and(|v| v.is_string()) {
            map.insert("cookies_ref".into(), serde_json::json!("[present]"));
        }
    }
}

fn is_http(url: &str) -> bool {
    let s = url.to_ascii_lowercase();
    s.starts_with("http://") || s.starts_with("https://")
}

// ---- IDM-style categories ---------------------------------------------

/// Map a file extension onto the seeded category names.
fn category_group_for_ext(ext: &str) -> &'static str {
    match ext {
        "zip" | "rar" | "7z" | "gz" | "bz2" | "xz" | "tar" | "tgz" | "zst" | "lz" | "cab"
        | "iso" => "Compressed",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "rtf" | "epub"
        | "odt" | "csv" | "md" => "Documents",
        "mp3" | "flac" | "wav" | "m4a" | "ogg" | "opus" | "aac" | "wma" | "alac" => "Music",
        "exe" | "msi" | "msix" | "apk" | "deb" | "rpm" | "dmg" | "pkg" | "jar" | "bin"
        | "appimage" => "Programs",
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "mpg" | "mpeg" | "ts"
        | "3gp" => "Video",
        _ => "Other",
    }
}

/// Lower-cased extension of the URL path's file name, if it has one.
fn url_file_ext(url: &str) -> Option<String> {
    let without_query = url.split(['?', '#']).next()?;
    let name = without_query.rsplit('/').next()?;
    let ext = name.rsplit('.').next()?;
    if ext.is_empty() || ext.len() > 8 || ext == name {
        return None;
    }
    let e = ext.to_ascii_lowercase();
    e.chars().all(|c| c.is_ascii_alphanumeric()).then_some(e)
}

/// IDM-style auto-categorization: pick the category matching the URL's
/// file extension when caller, site and rule chose none.
fn infer_category_for_url(store: &Store, url: &str) -> Option<String> {
    let ext = url_file_ext(url)?;
    let group = category_group_for_ext(&ext);
    let cats = store.list_categories().ok()?;
    cats.iter()
        .find(|c| c.name.eq_ignore_ascii_case(group))
        .map(|c| c.id.clone())
}

/// Make a category name safe as a single path segment.
fn sanitize_category_dir(name: &str) -> String {
    // A32: single safe component — separators, Windows-illegal and
    // control characters replaced, reserved device names defused,
    // length bounded.
    // Take the last path segment first so "../../etc" -> "etc".
    let name = name
        .rsplit(['/', '\\'])
        .find(|seg| !seg.trim_matches('.').is_empty())
        .unwrap_or(name);
    let cleaned: String = name
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    let mut out: String = trimmed.chars().take(64).collect();
    while out.ends_with(['.', ' ']) {
        out.pop();
    }
    if out.is_empty() {
        return "Other".to_string();
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        out.push('_');
    }
    out
}

/// Folder for a category without an explicit path: `<default>/<Name>`
/// (IDM-style per-category subfolders that follow the default folder).
fn category_subfolder(store: &Store, name: &str) -> String {
    let base = crate::normalize_save_path(store.default_save_path().ok())
        .unwrap_or_else(crate::default_download_dir);
    std::path::Path::new(&base)
        .join(sanitize_category_dir(name))
        .to_string_lossy()
        .into_owned()
}

/// Monitor thread body: probe -> engine run -> persist -> finalize.
fn monitor_run(
    store_arc: Arc<Mutex<Store>>,
    running: Arc<Mutex<HashMap<String, Arc<RunCtl>>>>,
    manager: Arc<DownloadManager>,
    ctl: Arc<RunCtl>,
    row: DownloadRow,
) {
    let id = row.id.clone();
    let mut state = DownloadState::Probing;

    // The engine speaks http/https only.
    if !is_http(&row.url) {
        let err = DmError::new(
            "unsupported_scheme",
            format!(
                "the download engine handles http/https in this release: {}",
                row.url
            ),
        )
        .with_hint("ftp and magnet support arrives in a later phase");
        finish_unsuccessful(&store_arc, &running, &id, Some(err));
        manager.pump();
        return;
    }

    let mut engine_headers: Vec<(String, String)> = match &row.headers_json {
        Some(json) => serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json)
            .map(|m| {
                m.into_iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_owned())))
                    .collect()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    };
    if let Some(referer) = &row.referer {
        if !referer.is_empty()
            && !engine_headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("referer"))
        {
            engine_headers.push(("Referer".to_owned(), referer.clone()));
        }
    }
    // Global proxy setting, read at dispatch so changes apply to new
    // downloads without a restart. Invalid stored value fails closed.
    let proxy = {
        let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
        match crate::configured_proxy(&store) {
            Ok(proxy) => proxy,
            Err(e) => {
                finish_unsuccessful(
                    &store_arc,
                    &running,
                    &id,
                    Some(DmError::new(
                        "invalid_proxy",
                        format!("invalid proxy setting: {e}"),
                    )),
                );
                manager.pump();
                return;
            }
        }
    };
    // Probe to learn final URL / filename / validators (with the same
    // forwarded headers the engine will use for range requests).
    let client =
        match probe_client_with_proxy_guarded(proxy.as_deref(), url_needs_ssrf_guard(&row.url)) {
            Ok(c) => c,
            Err(e) => {
                finish_unsuccessful(&store_arc, &running, &id, Some(e.to_dm_error()));
                manager.pump();
                return;
            }
        };
    let probed = match probe_with_headers(&row.url, &client, &engine_headers) {
        Ok(p) => p,
        Err(e) => {
            finish_unsuccessful(&store_arc, &running, &id, Some(e.to_dm_error()));
            manager.pump();
            return;
        }
    };
    let raw_filename = row
        .filename
        .clone()
        .or_else(|| probed.filename_hint.clone())
        .unwrap_or_else(|| dm_engine::util::filename_from_url(&probed.final_url));
    let filename = dm_engine::util::sanitize_filename(&raw_filename);
    // Auto-rename on a name collision instead of failing at start or
    // on retry: a finished file, another download's resume state, or
    // another active/paused row targeting the same name in the same
    // folder moves this download to `file (1).bin`, `file (2).bin`, …
    // The renamed name is stored below so the card, open-file and
    // extract paths all point at the real file. The engine re-checks
    // under its destination lock, covering same-name races that start
    // after this check; the outcome filename is synced back on finish.
    let filename = {
        let dest_dir = PathBuf::from(&row.save_path);
        let taken_by_row: Vec<String> = {
            let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
            store
                .list_downloads(&ListFilter {
                    limit: 1000,
                    ..Default::default()
                })
                .map(|rows| {
                    rows.into_iter()
                        .filter(|r| {
                            r.id != id
                                && r.save_path == row.save_path
                                && matches!(
                                    r.state,
                                    DownloadState::Probing
                                        | DownloadState::Downloading
                                        | DownloadState::Paused
                                        | DownloadState::Merging
                                        | DownloadState::Verifying
                                )
                        })
                        .filter_map(|r| r.filename)
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut chosen = filename.clone();
        for n in 0..1000 {
            let candidate = dm_engine::dedupe_candidate_name(&filename, n);
            if taken_by_row
                .iter()
                .any(|t| t.eq_ignore_ascii_case(&candidate))
            {
                continue;
            }
            if dm_engine::destination_is_available(&dest_dir.join(&candidate), Some(&row.url)) {
                chosen = candidate;
                break;
            }
        }
        chosen
    };
    let metadata_result = {
        let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
        match store.get_download(&id) {
            Ok(None) => None,
            Err(e) => Some(Err(e)),
            Ok(Some(_)) => Some(store.set_meta(
                &id,
                Some(&probed.final_url),
                Some(&filename),
                probed.total.map(|t| t as i64),
                probed.etag.as_deref(),
                probed.last_modified.as_deref(),
            )),
        }
    };
    match metadata_result {
        None => {
            cleanup(&running, &id);
            manager.pump();
            return;
        }
        Some(Err(e)) => {
            finish_unsuccessful(&store_arc, &running, &id, Some(e.to_dm_error()));
            manager.pump();
            return;
        }
        Some(Ok(())) => {}
    }
    let dest_dir = PathBuf::from(&row.save_path);
    let part_path = {
        let mut os = dest_dir.join(&filename).into_os_string();
        os.push(".part");
        PathBuf::from(os)
    };

    #[cfg(feature = "experimental-publication-proof")]
    if row.run_id.is_none() {
        finish_unsuccessful(
            &store_arc,
            &running,
            &id,
            Some(DmError::new(
                "missing_run_id",
                "Experimental publication requires a run identity",
            )),
        );
        manager.pump();
        return;
    }

    let opts = DownloadOptions {
        connections: (row.connections.clamp(1, 32)) as usize,
        speed_limit_bps: row.speed_limit_bps.max(0) as u64,
        global_bandwidth: Some(manager.global_bandwidth.clone()),
        queue_bandwidth: Some(ctl.queue_bandwidth.clone()),
        dest_dir: dest_dir.clone(),
        filename: Some(filename.clone()),
        overwrite: false,
        #[cfg(feature = "experimental-publication-proof")]
        publication_proof_id: row.run_id.clone(),
        headers: engine_headers,
        proxy,
        ..DownloadOptions::default()
    };
    let mut running_engine: Running = match start(&row.url, opts) {
        Ok(r) => r,
        Err(e) => {
            finish_unsuccessful(&store_arc, &running, &id, Some(e.to_dm_error()));
            manager.pump();
            return;
        }
    };

    let mut cancel_sent = false;
    let mut last_persisted: u64 = 0;
    let mut last_persist_at = Instant::now();
    let result: Result<dm_engine::DownloadOutcome, EngineError>;
    loop {
        if ctl.cancel.load(Ordering::SeqCst) && !cancel_sent {
            running_engine.handle.cancel();
            cancel_sent = true;
        }
        if let Some(p) = running_engine.handle.latest_progress() {
            if state == DownloadState::Probing {
                let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
                let _ = store.update_state(&id, DownloadState::Downloading);
                state = DownloadState::Downloading;
            }
            let now = Instant::now();
            if p.downloaded > last_persisted + 64 * 1024
                || now.duration_since(last_persist_at) >= Duration::from_millis(500)
            {
                let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(store.get_download(&id), Ok(None)) {
                    // Row removed underneath us: stop quietly.
                    drop(store);
                    running_engine.handle.cancel();
                    result = running_engine.wait();
                    break;
                }
                let _ = store.update_progress(&id, p.downloaded as i64, p.total.map(|t| t as i64));
                sync_segments(&store, &id, &part_path);
                last_persisted = p.downloaded;
                last_persist_at = now;
            }
        }
        match running_engine.try_wait() {
            Some(r) => {
                result = r;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }

    // Final persistence, then state transition.
    {
        let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
        let exists = matches!(store.get_download(&id), Ok(Some(_)));
        if exists {
            sync_segments(&store, &id, &part_path);
        }
    }
    match result {
        Ok(outcome) => {
            let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
            // The engine may have auto-renamed past a collision that
            // appeared after the manager's check; store the real
            // published name so open-file/extract target the right file.
            if let Some(name) = outcome
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty() && *n != filename)
            {
                let _ = store.set_meta(&id, None, Some(&name), None, None, None);
            }
            let mut extract_path: Option<PathBuf> = None;
            // The engine has already published the file. Commit completion and
            // history together, or leave the row active and fail closed: restore
            // will detect the destination instead of starting a second transfer.
            if let (Ok(Some(current)), Some(run_id), Ok(size)) = (
                store.get_download(&id),
                row.run_id.as_deref(),
                i64::try_from(outcome.total_bytes),
            ) {
                // Segment lanes are best effort; never prevent the atomic handoff.
                if let Ok(segments) = store.list_segments(&id) {
                    if segments.is_empty() && size > 0 {
                        let _ = store.replace_segments(
                            &id,
                            &[SegmentRow {
                                download_id: id.clone(),
                                idx: 0,
                                start: 0,
                                end: size,
                                downloaded: size,
                            }],
                        );
                    }
                }
                match store.commit_published_completion(&id, current.generation, run_id, size) {
                    Ok(Some(done)) => {
                        // Auto-extract (opt-in): unpack completed ZIP files
                        // into a sibling folder; the archive is kept.
                        let enabled = store.get_setting("auto_extract").ok().flatten().as_deref()
                            == Some("1");
                        if enabled {
                            if let Some(name) = done.filename.as_deref().filter(|n| !n.is_empty()) {
                                let path = PathBuf::from(&done.save_path).join(name);
                                if path
                                    .extension()
                                    .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
                                {
                                    extract_path = Some(path);
                                }
                            }
                        }
                    }
                    _ => eprintln!(
                        "Getrix: unable to commit a published download; recovery required"
                    ),
                }
            } else {
                eprintln!("Getrix: unable to commit a published download; recovery required");
            }
            if let Some(path) = extract_path {
                let spawned = std::thread::Builder::new().spawn(move || {
                    match crate::extract::extract_zip(&path) {
                        Ok(dest) => eprintln!("Getrix: extracted {}", dest.display()),
                        Err(e) => eprintln!("Getrix: auto-extract failed: {e}"),
                    }
                });
                if spawned.is_err() {
                    eprintln!("Getrix: auto-extract could not start");
                }
            }
            cleanup(&running, &id);
        }
        Err(EngineError::PublicationUnconfirmed) => {
            finish_unconfirmed(&store_arc, &running, &id);
        }
        Err(EngineError::Cancelled) => {
            finish_unsuccessful(&store_arc, &running, &id, None);
            manager.pump();
            return;
        }
        Err(e) => {
            finish_unsuccessful(&store_arc, &running, &id, Some(e.to_dm_error()));
            manager.pump();
            return;
        }
    }
    manager.pump();
}

// The atomic error/state write takes precedence over a persisted stop. If
// the handoff fails, retain the active row so restart can inspect evidence.
fn finish_unconfirmed(
    store_arc: &Arc<Mutex<Store>>,
    running: &Arc<Mutex<HashMap<String, Arc<RunCtl>>>>,
    id: &str,
) {
    let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
    match store.get_download(id) {
        Ok(Some(current)) => {
            if !matches!(
                store.recover_interrupted_download(id, current.generation, false, true),
                Ok(Some(_))
            ) {
                eprintln!("Getrix: unable to record ambiguous publication; recovery required");
            }
        }
        _ => eprintln!("Getrix: unable to record ambiguous publication; recovery required"),
    }
    cleanup(running, id);
}

// Called only after the probe or engine has stopped; the store lock serializes
// the last command with finalization and retirement of this run. The durable
// request is authoritative, including if a crash followed its commit but
// preceded the in-memory signal.
fn finish_unsuccessful(
    store_arc: &Arc<Mutex<Store>>,
    running: &Arc<Mutex<HashMap<String, Arc<RunCtl>>>>,
    id: &str,
    error: Option<DmError>,
) {
    let store = store_arc.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(Some(current)) = store.get_download(id) {
        let (target, reason) = match current.pending_stop {
            dm_store::PendingStop::UserCancel => {
                (DownloadState::Cancelled, dm_store::PauseReason::None)
            }
            dm_store::PendingStop::UserPause => {
                (DownloadState::Paused, dm_store::PauseReason::User)
            }
            dm_store::PendingStop::SchedulerPause => {
                (DownloadState::Paused, dm_store::PauseReason::Scheduler)
            }
            dm_store::PendingStop::None if error.is_some() => {
                (DownloadState::Failed, dm_store::PauseReason::None)
            }
            dm_store::PendingStop::None => (DownloadState::Paused, dm_store::PauseReason::User),
        };
        if target == DownloadState::Failed {
            let _ = store.set_error(id, error.as_ref());
        } else {
            let _ = store.set_error(id, None);
        }
        let _ = store.compare_and_set_download_state(
            id,
            current.generation,
            target,
            reason,
            current.manual_start,
        );
    }
    cleanup(running, id);
}

fn cleanup(running: &Arc<Mutex<HashMap<String, Arc<RunCtl>>>>, id: &str) {
    running.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
}

/// Mirrors engine sidecar completed ranges into the segments table.
fn sync_segments(store: &Store, id: &str, part_path: &std::path::Path) {
    if let Some(sc) = Sidecar::load(part_path) {
        let rows: Vec<SegmentRow> = sc
            .completed
            .iter()
            .enumerate()
            .map(|(i, s)| SegmentRow {
                download_id: id.to_owned(),
                idx: i as i64,
                start: s.start as i64,
                end: s.end as i64,
                downloaded: (s.end - s.start) as i64,
            })
            .collect();
        let _ = store.replace_segments(id, &rows);
    }
}

// DmError builder convenience local to the manager.
trait WithHint {
    fn with_hint(self, hint: &str) -> DmError;
}

impl WithHint for DmError {
    fn with_hint(mut self, hint: &str) -> DmError {
        self.hint = Some(hint.to_owned());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_component_validation() {
        for bad in [
            "../victim",
            "..",
            ".",
            "/etc/passwd",
            "a/b",
            "a\\b",
            "C:\\victim",
            "file:stream",
            "",
        ] {
            assert!(validate_filename_component(bad).is_err(), "{bad}");
        }
        for good in ["file.zip", "my file (1).mp4", ".hidden"] {
            assert!(validate_filename_component(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn safe_delete_path_refuses_traversal() {
        assert!(safe_delete_path("/tmp/dl", "../../victim").is_none());
        assert!(safe_delete_path("/tmp/dl", "/etc/passwd").is_none());
        assert!(safe_delete_path("/tmp/dl", "a/b").is_none());
        assert_eq!(
            safe_delete_path("/tmp/dl", "file.zip"),
            Some(PathBuf::from("/tmp/dl/file.zip"))
        );
        assert_eq!(
            safe_delete_path("/tmp/dl/", "file.zip"),
            Some(PathBuf::from("/tmp/dl/file.zip"))
        );
    }

    #[test]
    fn remove_delete_file_cannot_escape_save_path() {
        // Legacy/malicious row: filename points at a sentinel outside
        // save_path. remove{delete_file} must not unlink it.
        let base = std::env::temp_dir().join(format!(
            "getrix-a02-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let save = base.join("downloads");
        std::fs::create_dir_all(&save).unwrap();
        let sentinel = base.join("victim.txt");
        std::fs::write(&sentinel, b"keep me").unwrap();

        let mgr = DownloadManager::shared(Store::open_in_memory().unwrap());
        let id = {
            let store = mgr.store().lock().unwrap_or_else(|e| e.into_inner());
            let mut nd =
                NewDownload::direct("https://example.com/f", save.to_string_lossy().into_owned());
            nd.filename = Some("../victim.txt".into());
            store.insert_download(&nd).unwrap().id
        };
        mgr.remove(&id, true).unwrap();
        assert!(sentinel.exists(), "sentinel outside save_path was deleted");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn poisoned_store_lock_does_not_cascade() {
        // A thread panicking while holding the store lock (e.g. a
        // monitor hitting a transient DB error) must not make every
        // later API call panic on the poisoned mutex.
        let mgr = DownloadManager::shared(Store::open_in_memory().unwrap());
        let store = mgr.store().clone();
        let _ = std::thread::spawn(move || {
            let _guard = store.lock().unwrap_or_else(|e| e.into_inner());
            panic!("simulated monitor failure");
        })
        .join();
        assert!(mgr.store().is_poisoned());
        assert_eq!(mgr.running_count(), 0);
        assert!(mgr.get_row("missing").is_err());
    }

    #[test]
    fn restore_recovers_merging_row() {
        // A crash during merging/verifying must not leave the row
        // apparently active forever (it also blocks when-done).
        let mgr = DownloadManager::shared(Store::open_in_memory().unwrap());
        let dir = std::env::temp_dir();
        let id = {
            let store = mgr.store().lock().unwrap_or_else(|e| e.into_inner());
            store.set_setting("auto_resume", "0").unwrap();
            let mut nd = NewDownload::direct(
                "https://example.com/f.zip",
                dir.to_string_lossy().into_owned(),
            );
            nd.filename = Some("getrix-restore-merging-absent.zip".into());
            let row = store.insert_download(&nd).unwrap();
            store
                .update_state(&row.id, DownloadState::Downloading)
                .unwrap();
            store.update_state(&row.id, DownloadState::Merging).unwrap();
            row.id
        };
        mgr.restore().unwrap();
        assert_eq!(mgr.get_row(&id).unwrap().state, DownloadState::Paused);
    }

    #[test]
    fn category_dir_sanitization() {
        assert_eq!(sanitize_category_dir("CON"), "CON_");
        assert_eq!(sanitize_category_dir("a\u{1}b"), "a_b");
        assert_eq!(sanitize_category_dir("../../etc"), "etc");
        assert!(sanitize_category_dir(&"x".repeat(300)).len() <= 64);
        assert_eq!(sanitize_category_dir("Video"), "Video");
    }
}
