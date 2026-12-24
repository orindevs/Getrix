//! Download execution (docs/10 §3–7): ranged multi-connection workers,
//! single-stream fallback, retry with backoff, If-Range resume checks,
//! preallocated positional writes, speed limiting, progress reporting.
//!
//! Resume safety: bytes are written to `<dest>.part` *before* the sidecar
//! records the range as complete, and the sidecar is written atomically.
//! A kill-9 can therefore only lose progress, never corrupt state.

use crate::error::EngineError;
use crate::model::{DownloadOptions, Progress, Sidecar};
use crate::plan::{lease_size, validate_completed, Planner};
use crate::probe::{
    download_client_with_proxy_guarded, probe_client_with_proxy_guarded, probe_with_headers,
    send_following_redirects, url_needs_ssrf_guard, ProbeResult,
};
use crate::util::{self, PositionalWriter, TokenBucket};
use crate::Segment;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const CHUNK: usize = 256 * 1024;
const DEFAULT_FILENAME: &str = "download.bin";
/// Upper bound on `file (n).bin` rename attempts before giving up.
const MAX_DEDUPE_ATTEMPTS: u32 = 1000;

/// The `n`-th auto-rename candidate for `filename`: `n == 0` is the
/// name itself, then `file (1).bin`, `file (2).bin`, … A name that
/// already ends in ` (k)` continues from `k + 1` instead of nesting
/// (`file (1).bin` → `file (2).bin`, like browsers do).
pub fn dedupe_candidate_name(filename: &str, n: u32) -> String {
    if n == 0 {
        return filename.to_owned();
    }
    let (stem, ext) = match filename.rfind('.') {
        // A leading dot is part of the name (`.hidden`), not an extension.
        Some(i) if i > 0 && i + 1 < filename.len() => (&filename[..i], &filename[i..]),
        _ => (filename, ""),
    };
    let (base, start) = match stem
        .strip_suffix(')')
        .and_then(|s| s.rfind(" (").map(|i| (&s[..i], &s[i + 2..])))
        .and_then(|(b, k)| k.parse::<u32>().ok().map(|k| (b, k)))
    {
        Some((b, k)) if !b.is_empty() => (b, k),
        _ => (stem, 0),
    };
    format!("{base} ({}){ext}", start + n)
}

/// `<dest>.part` path for a destination.
fn part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_owned();
    os.push(".part");
    PathBuf::from(os)
}

/// True when a fresh download may use `dest` without clobbering
/// anything: no finished file there, and no other download's resume
/// state (`.part` + sidecar for a different URL) to preserve. A
/// `.part` whose sidecar names `url` is this download's own resume
/// state and keeps the name; a sidecar-less `.part` is an orphan the
/// engine has always reused/truncated.
pub fn destination_is_available(dest: &Path, url: Option<&str>) -> bool {
    if dest.exists() {
        return false;
    }
    let part = part_path(dest);
    if part.exists() {
        if let Some(sc) = Sidecar::load(&part) {
            let own = url
                .is_some_and(|u| util::strip_url_userinfo(&sc.url) == util::strip_url_userinfo(u));
            if !own {
                return false;
            }
        }
    }
    true
}

/// First available auto-renamed variant of `filename` in `dest_dir`
/// (`file.bin`, else `file (1).bin`, …), filesystem state only. The
/// engine re-checks under the destination lock at start, so a race
/// with a concurrent same-name download still renames instead of
/// failing with a lock error.
pub fn unique_destination_filename(dest_dir: &Path, filename: &str, url: Option<&str>) -> String {
    for n in 0..MAX_DEDUPE_ATTEMPTS {
        let candidate = dedupe_candidate_name(filename, n);
        if destination_is_available(&dest_dir.join(&candidate), url) {
            return candidate;
        }
    }
    dedupe_candidate_name(filename, MAX_DEDUPE_ATTEMPTS)
}

/// Outcome of a finished download.
#[derive(Debug)]
pub struct DownloadOutcome {
    /// Final file path.
    pub path: PathBuf,
    /// Bytes downloaded (total file size).
    pub total_bytes: u64,
    /// Whether the server accepted ranges.
    pub ranged: bool,
}

/// A running download: cancellation flag + progress receiver.
pub struct DownloadHandle {
    cancel: Arc<AtomicBool>,
    progress_rx: mpsc::Receiver<Progress>,
    latest: std::sync::Mutex<Option<Progress>>,
    limiter: Arc<TokenBucket>,
}

impl DownloadHandle {
    /// Requests cancellation; the engine persists state and returns
    /// `EngineError::Cancelled` from `wait` so the download can resume.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Changes the per-download speed limit mid-transfer (0 = unlimited).
    pub fn set_speed_limit(&self, bytes_per_sec: u64) {
        self.limiter.set_rate(bytes_per_sec);
    }

    /// Latest available progress snapshot (drains the channel,
    /// caches the newest so repeated polls between engine emits
    /// still return the current value).
    pub fn latest_progress(&self) -> Option<Progress> {
        let mut last = None;
        while let Ok(p) = self.progress_rx.try_recv() {
            last = Some(p);
        }
        let mut cache = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some() {
            *cache = last;
        }
        cache.clone()
    }
}

/// Per-worker throughput tracking for slow-worker replacement
/// (docs/10 §6): an EMA of chunk rate over the current range plus
/// the last-progress instant for stall diagnostics.
struct WorkerStat {
    inner: Mutex<WorkerStatInner>,
}

struct WorkerStatInner {
    /// EMA throughput in bytes/sec for the current range attempt.
    ema_bps: f64,
    /// Current measurement window (start instant, bytes in window).
    window_start: Instant,
    window_bytes: u64,
    /// Instant of the last chunk received.
    last_progress: Instant,
}

impl WorkerStat {
    fn new() -> Self {
        Self {
            inner: Mutex::new(WorkerStatInner {
                ema_bps: 0.0,
                window_start: Instant::now(),
                window_bytes: 0,
                last_progress: Instant::now(),
            }),
        }
    }

    /// Resets the measurement window for a new range attempt.
    fn reset_range(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        g.ema_bps = 0.0;
        g.window_start = now;
        g.window_bytes = 0;
        g.last_progress = now;
    }

    fn on_chunk(&self, n: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        g.last_progress = now;
        g.window_bytes += n;
        let dt = now.duration_since(g.window_start).as_secs_f64();
        if dt >= 1.0 {
            let inst = g.window_bytes as f64 / dt;
            g.ema_bps = if g.ema_bps == 0.0 {
                inst
            } else {
                0.7 * g.ema_bps + 0.3 * inst
            };
            g.window_start = now;
            g.window_bytes = 0;
        }
    }

    fn rate_bps(&self) -> f64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).ema_bps
    }
}

/// Median of a set of rates (0.0 for empty).
fn median_rate(rates: &[f64]) -> f64 {
    if rates.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<f64> = rates.iter().copied().filter(|r| *r > 0.0).collect();
    if sorted.is_empty() {
        return 0.0;
    }
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

/// Ramp rule (docs/10 §6): grow by one connection when aggregate
/// throughput improved at least 5% since the last 500ms sample
/// (warmup: the first positive sample always grows once).
fn should_ramp(prev_bps: f64, cur_bps: f64) -> bool {
    if cur_bps <= 0.0 {
        return false;
    }
    if prev_bps <= 0.0 {
        return true;
    }
    cur_bps >= prev_bps * 1.05
}

/// 429 halving (docs/10 §6): cap drops to half, never below 1.
fn halved_cap(current: usize) -> usize {
    (current / 2).max(1)
}

/// Process-session per-host concurrency caps learned from 429s
/// (docs/10 §6): a host that rate-limited one download starts the
/// next one capped instead of rediscovering the limit. Entries expire
/// after 10 minutes so one transient 429 does not cap a host for the
/// whole process lifetime (C18).
const SESSION_CAP_TTL: Duration = Duration::from_secs(600);

fn session_caps() -> &'static Mutex<HashMap<String, (usize, Instant)>> {
    static CAPS: OnceLock<Mutex<HashMap<String, (usize, Instant)>>> = OnceLock::new();
    CAPS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn session_host_cap(host: &str) -> Option<usize> {
    let mut g = session_caps().lock().unwrap_or_else(|e| e.into_inner());
    match g.get(host) {
        Some(&(cap, learned)) if learned.elapsed() < SESSION_CAP_TTL => Some(cap),
        Some(_) => {
            g.remove(host);
            None
        }
        None => None,
    }
}

fn record_session_host_cap(host: &str, cap: usize) {
    let mut g = session_caps().lock().unwrap_or_else(|e| e.into_inner());
    // Bound growth: drop expired entries, and if still huge, start over.
    g.retain(|_, &mut (_, learned)| learned.elapsed() < SESSION_CAP_TTL);
    if g.len() > 1024 {
        g.clear();
    }
    let entry = g.entry(host.to_owned()).or_insert((cap, Instant::now()));
    entry.0 = entry.0.min(cap);
    entry.1 = Instant::now();
}

/// Session-cap key: scheme + host + port, IPv6-safe (C18).
fn url_host_key(url: &str) -> String {
    let scheme = dm_core::url_scheme(url);
    let host = dm_core::url_host(url);
    let rest = url.split("://").nth(1).unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let port = if let Some(end) = hostport.strip_prefix('[').and_then(|r| r.find(']')) {
        hostport[end + 2..]
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
    } else {
        hostport
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
    };
    let default_port = match scheme.as_str() {
        "https" => 443,
        "ftp" => 21,
        _ => 80,
    };
    format!("{scheme}://{host}:{}", port.unwrap_or(default_port))
}

/// Strong ETags only may be sent in `If-Range` (RFC 9110); weak
/// validators (`W/"…"`) are dropped there (C05).
fn strong_etag(etag: &Option<String>) -> Option<&str> {
    etag.as_deref()
        .filter(|e| !e.trim_start().starts_with("W/"))
}

/// Interruptible sleep: returns false promptly on cancellation (C12).
fn sleep_cancellable(dur: Duration, cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + dur;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

/// Shared engine state across worker threads.
struct Shared {
    client: reqwest::blocking::Client,
    /// Current fetch URL; refreshed on signed-URL expiry (C11).
    url: Mutex<String>,
    final_url: String,
    total: u64,
    total_known: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
    writer: PositionalWriter,
    limiter: Arc<TokenBucket>,
    global_bandwidth: Option<Arc<crate::bandwidth::BandwidthBudget>>,
    queue_bandwidth: Option<Arc<crate::bandwidth::BandwidthBudget>>,
    progress_tx: mpsc::SyncSender<Progress>,
    cancel: Arc<AtomicBool>,
    /// Set when any worker hits a fatal error.
    fatal: Mutex<Option<EngineError>>,
    /// Completed ranges (for the sidecar), updated on finish.
    completed: Mutex<Vec<Segment>>,
    /// .part path (for sidecar writes).
    part_path: PathBuf,
    /// Original URL (full, for re-probe on signed-URL expiry).
    orig_url: String,
    /// Last signed-URL refresh, to avoid re-probe stampedes.
    last_url_refresh: Mutex<Option<Instant>>,
    /// Smooth speed estimation: (last_bytes, last_instant, ema_bps).
    speed: Mutex<(u64, Instant, f64)>,
    /// Extra request headers from DownloadOptions (Cookie, Referer, ...).
    headers: Vec<(String, String)>,
    /// Destination directory (unknown-length disk bound checks).
    dest_dir: PathBuf,
    /// Configured proxy, reused for signed-URL re-probes.
    proxy: Option<String>,
    /// Lowercased host for session concurrency caps.
    host: String,
    /// Effective target concurrency (options min session cap).
    target_concurrency: usize,
    /// Live concurrency cap; 429 responses halve it (docs/10 §6).
    concurrency_cap: AtomicUsize,
    /// Workers currently inside worker_loop.
    active_workers: AtomicUsize,
    /// Shared Retry-After deadline: no new range requests before it.
    retry_after_until: Mutex<Option<Instant>>,
    /// Per-worker throughput stats (slow-worker replacement).
    worker_stats: Mutex<Vec<Arc<WorkerStat>>>,
    /// Stall timer: max gap between body chunks before a lease is
    /// abandoned (docs/10 §6).
    stall_timeout: Duration,
    /// Bytes of completed leases (live progress source; the planner
    /// also counts in-flight leases, which would double-report).
    done_counter: AtomicUsize,
    /// Bytes written by in-flight ranged leases (live progress).
    inflight_bytes: AtomicUsize,
}

/// Applies extra headers, skipping Range/If-Range (engine-managed).
#[allow(dead_code)]
fn apply_extra_headers(
    mut req: reqwest::blocking::RequestBuilder,
    headers: &[(String, String)],
) -> reqwest::blocking::RequestBuilder {
    for (name, value) in headers {
        if util::is_managed_header(name) {
            continue;
        }
        req = req.header(name.as_str(), value.as_str());
    }
    req
}

impl Shared {
    fn set_fatal(&self, e: EngineError) {
        let mut g = self.fatal.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(e);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn emit_progress(&self, downloaded: u64) {
        // Progress never exceeds the known total (C15).
        let downloaded = match self.total_known {
            Some(t) => downloaded.min(t),
            None => downloaded,
        };
        let mut sp = self.speed.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let dt = now.duration_since(sp.1).as_secs_f64();
        if dt >= 0.25 {
            let inst = (downloaded.saturating_sub(sp.0)) as f64 / dt;
            sp.2 = if sp.2 == 0.0 {
                inst
            } else {
                0.7 * sp.2 + 0.3 * inst
            };
            sp.0 = downloaded;
            sp.1 = now;
        }
        let speed = sp.2;
        let total = self.total;
        let eta = if speed > 1024.0 && total > downloaded {
            Some((total - downloaded) as f64 / speed)
        } else {
            None
        };
        // Bounded channel + try_send: stale progress is dropped rather
        // than accumulating unboundedly behind a stalled consumer (C20).
        let _ = self.progress_tx.try_send(Progress {
            downloaded,
            total: self.total_known,
            speed_bps: speed,
            eta_secs: eta,
        });
    }

    fn record_completed(&self, seg: Segment) {
        self.done_counter
            .fetch_add((seg.end - seg.start) as usize, Ordering::SeqCst);
        let mut g = self.completed.lock().unwrap_or_else(|e| e.into_inner());
        g.push(seg);
        // Merge adjacent/overlapping ranges before persisting:
        // serializing every 4 MiB lease on every completion is
        // quadratic in file size (sidecar persistence finding).
        if let Some(merged) = validate_completed(&g, self.total_known.unwrap_or(u64::MAX)) {
            *g = merged;
        }
        // Persist sidecar after bytes are written and synced, so the
        // journal never claims ranges that are not durable (C06). A
        // failure is fatal and visible, not silently ignored.
        let sidecar = Sidecar {
            version: Sidecar::VERSION,
            url: self.orig_url.clone(),
            final_url: self.final_url.clone(),
            total: self.total_known,
            etag: self.etag.clone(),
            last_modified: self.last_modified.clone(),
            completed: g.clone(),
        };
        drop(g);
        if let Err(e) = self
            .writer
            .sync_all()
            .and_then(|()| sidecar.save(&self.part_path))
        {
            self.set_fatal(EngineError::Io(e));
        }
    }

    fn current_url(&self) -> String {
        self.url.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Re-probes the original URL after a 401/403/410 (signed-URL expiry,
    /// C11) and adopts the fresh final URL when size/validator still
    /// match. Returns true when a refresh happened.
    fn refresh_url(&self) -> bool {
        {
            let mut last = self
                .last_url_refresh
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
                return false;
            }
            *last = Some(Instant::now());
        }
        let Ok(client) = probe_client_with_proxy_guarded(
            self.proxy.as_deref(),
            url_needs_ssrf_guard(&self.orig_url),
        ) else {
            return false;
        };
        let Ok(probed) = probe_with_headers(&self.orig_url, &client, &self.headers) else {
            return false;
        };
        if let (Some(new_total), Some(total)) = (probed.total, self.total_known) {
            if new_total != total {
                return false;
            }
        }
        if let (Some(new_etag), Some(etag)) = (&probed.etag, &self.etag) {
            if new_etag != etag {
                return false;
            }
        }
        *self.url.lock().unwrap_or_else(|e| e.into_inner()) = probed.final_url;
        true
    }
}

impl Shared {
    fn register_worker(&self, stat: Arc<WorkerStat>) {
        self.worker_stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(stat);
    }

    fn unregister_worker(&self, stat: &Arc<WorkerStat>) {
        self.worker_stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|s| !Arc::ptr_eq(s, stat));
    }

    fn aggregate_speed(&self) -> f64 {
        self.speed.lock().unwrap_or_else(|e| e.into_inner()).2
    }

    /// 429 handling (docs/10 §6): honor Retry-After for the whole
    /// download, halve the concurrency cap, remember it per host.
    fn on_rate_limited(&self, retry_after: Duration) {
        let until = Instant::now() + retry_after.min(util::MAX_RETRY_AFTER);
        {
            let mut g = self
                .retry_after_until
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *g = Some(match *g {
                Some(t) if t > until => t,
                _ => until,
            });
        }
        let new_cap = halved_cap(self.concurrency_cap.load(Ordering::SeqCst));
        self.concurrency_cap.store(new_cap, Ordering::SeqCst);
        record_session_host_cap(&self.host, new_cap);
    }

    /// Blocks until the shared Retry-After deadline passes (or the
    /// download is cancelled / fatally failed).
    fn wait_retry_after(&self) {
        loop {
            if self.is_cancelled()
                || self
                    .fatal
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some()
            {
                return;
            }
            let remaining = {
                let g = self
                    .retry_after_until
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                g.map(|t| t.saturating_duration_since(Instant::now()))
            };
            match remaining {
                None | Some(Duration::ZERO) => return,
                Some(d) => std::thread::sleep(d.min(Duration::from_millis(100))),
            }
        }
    }

    /// Slow-worker replacement (docs/10 §6): true when this worker's
    /// EMA rate is under 25% of the median of the other workers.
    fn is_slow_worker(&self, me: &Arc<WorkerStat>) -> bool {
        let my_rate = me.rate_bps();
        if my_rate <= 0.0 {
            return false;
        }
        let others: Vec<f64> = self
            .worker_stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|s| !Arc::ptr_eq(s, me))
            .map(|s| s.rate_bps())
            .filter(|r| *r > 0.0)
            .collect();
        if others.is_empty() {
            return false;
        }
        let median = median_rate(&others);
        median > 0.0 && my_rate < 0.25 * median
    }
}

/// Result of starting a download: the handle plus a receiver for the
/// final outcome delivered over a side channel. `DownloadHandle::wait`
/// is implemented by the caller polling `try_wait`.
pub struct Running {
    /// Cancellation handle + progress.
    pub handle: DownloadHandle,
    outcome_rx: mpsc::Receiver<Result<DownloadOutcome, EngineError>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Running {
    /// Non-blocking completion check for polling UIs (CLI progress, app).
    /// Returns `Some(result)` exactly once when the download has finished.
    pub fn try_wait(&mut self) -> Option<Result<DownloadOutcome, EngineError>> {
        match self.outcome_rx.try_recv() {
            Ok(result) => {
                if let Some(j) = self.join.take() {
                    let _ = j.join();
                }
                Some(result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                // A panicked run thread is not a user cancel (C29).
                // The panic payload is deliberately not surfaced: it
                // can embed paths or signed URLs.
                if let Some(j) = self.join.take() {
                    let _ = j.join();
                }
                Some(Err(EngineError::Network(
                    "download stopped unexpectedly; retry".into(),
                )))
            }
        }
    }

    /// Blocks until the download finishes (or is cancelled).
    pub fn wait(mut self) -> Result<DownloadOutcome, EngineError> {
        loop {
            if let Some(result) = self.try_wait() {
                return result;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Starts a download in a background thread and returns immediately.
pub fn start(url: &str, opts: DownloadOptions) -> Result<Running, EngineError> {
    // Validate synchronously so callers learn about bad options from
    // start() itself, not as an async failure (C29).
    if opts.connections == 0 || opts.connections > 32 {
        return Err(EngineError::Invalid(format!(
            "connections must be 1..=32, got {}",
            opts.connections
        )));
    }
    let (progress_tx, progress_rx) = mpsc::sync_channel(64);
    let (outcome_tx, outcome_rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let limiter = Arc::new(TokenBucket::new(opts.speed_limit_bps));
    let url_owned = url.to_owned();
    let cancel_clone = cancel.clone();
    let limiter_clone = limiter.clone();
    let join = std::thread::Builder::new()
        .spawn(move || {
            let result = run(url_owned, opts, progress_tx, cancel_clone, limiter_clone);
            let _ = outcome_tx.send(result);
        })
        .map_err(EngineError::Io)?;
    Ok(Running {
        handle: DownloadHandle {
            cancel,
            progress_rx,
            latest: std::sync::Mutex::new(None),
            limiter,
        },
        outcome_rx,
        join: Some(join),
    })
}

fn run(
    url: String,
    mut opts: DownloadOptions,
    progress_tx: mpsc::SyncSender<Progress>,
    cancel: Arc<AtomicBool>,
    limiter: Arc<TokenBucket>,
) -> Result<DownloadOutcome, EngineError> {
    if opts.connections == 0 || opts.connections > 32 {
        return Err(EngineError::Invalid(format!(
            "connections must be 1..=32, got {}",
            opts.connections
        )));
    }
    // Clamp pathological options instead of burning retries instantly
    // or forever (C29).
    opts.stall_timeout = opts
        .stall_timeout
        .clamp(Duration::from_secs(1), Duration::from_secs(600));
    opts.max_retries = opts.max_retries.min(100);
    if cancel.load(Ordering::SeqCst) {
        return Err(EngineError::Cancelled);
    }
    // Probe on a side thread so pause/cancel acts promptly even while
    // response headers are outstanding (C12). The probe client's own
    // timeouts bound the abandoned thread.
    let probed = {
        let (tx, rx) = mpsc::channel();
        let probe_url = url.clone();
        let probe_headers = opts.headers.clone();
        let probe_proxy = opts.proxy.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            let result = probe_client_with_proxy_guarded(
                probe_proxy.as_deref(),
                url_needs_ssrf_guard(&probe_url),
            )
            .and_then(|client| probe_with_headers(&probe_url, &client, &probe_headers));
            let _ = tx.send(result);
        });
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(EngineError::Cancelled);
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => break result?,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(EngineError::Probe("probe thread ended".into()));
                }
            }
        }
    };
    let total = probed.total.unwrap_or(0);
    let _ = progress_tx.try_send(Progress {
        downloaded: 0,
        total: probed.total,
        speed_bps: 0.0,
        eta_secs: None,
    });

    // Decide the file name: explicit > Content-Disposition > URL path.
    let raw_name = opts
        .filename
        .clone()
        .or_else(|| probed.filename_hint.clone())
        .unwrap_or_else(|| util::filename_from_url(&probed.final_url));
    let filename = util::sanitize_filename(&raw_name);
    let filename = if filename.is_empty() {
        DEFAULT_FILENAME.to_owned()
    } else {
        filename
    };
    // Create the destination directory when missing (CLI/API ergonomics:
    // `get --dest new/folder` should just work).
    std::fs::create_dir_all(&opts.dest_dir)?;

    // Pick the destination, auto-renaming on collision instead of
    // failing: a finished file with this name, another download's
    // resume state, or a same-name download already running (its
    // destination lock is held) all move this download to
    // `file (1).bin`, `file (2).bin`, … Its own `.part`+sidecar
    // keeps the original name so resume/retry still works. Explicit
    // overwrite keeps the exact name and only fails if that name is
    // actively downloading.
    // Hold the destination lock for the entire transfer, including
    // publication and sidecar cleanup. The guard unlinks the lock file
    // on drop (W11: no .getrix-lock litter in the user's folder). This
    // is safe with try_lock semantics: a contender that opened the old
    // inode fails try_lock while we hold it and renames; a contender
    // arriving after unlink creates a fresh lock file, by which time
    // this transfer has finished all destination work.
    let (dest, part, _destination_lock) = if opts.overwrite {
        let dest = opts.dest_dir.join(&filename);
        let lock = match lock_destination(&dest) {
            Ok(lock) => lock,
            Err(LockError::InUse) => {
                return Err(EngineError::Invalid(
                    "another download is already using this file name; \
                     wait for it to finish or choose another name"
                        .into(),
                ));
            }
            Err(LockError::Engine(e)) => return Err(e),
        };
        let part = part_path(&dest);
        (dest, part, lock)
    } else {
        let mut chosen = None;
        for n in 0..MAX_DEDUPE_ATTEMPTS {
            let candidate = opts.dest_dir.join(dedupe_candidate_name(&filename, n));
            if !destination_is_available(&candidate, Some(&url)) {
                continue;
            }
            match lock_destination(&candidate) {
                Ok(lock) => {
                    let part = part_path(&candidate);
                    chosen = Some((candidate, part, lock));
                    break;
                }
                // Same name already downloading: rename, don't fail.
                Err(LockError::InUse) => continue,
                Err(LockError::Engine(e)) => return Err(e),
            }
        }
        match chosen {
            Some(c) => c,
            None => return Err(EngineError::FileExists(filename.clone())),
        }
    };

    #[cfg(feature = "experimental-publication-proof")]
    if let Some(id) = opts.publication_proof_id.as_deref() {
        if opts.overwrite {
            return Err(EngineError::Invalid(
                "experimental proof does not support overwrite".into(),
            ));
        }
        crate::publication::proof_path(&dest, id)?;
    }

    // Crash after hard-link publication but before cleanup: dest and
    // .part are the same inode. That download already published; clean
    // up instead of demanding manual review or republishing (C25).
    if dest.exists() && part.exists() && same_file(&dest, &part) {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(Sidecar::sidecar_path(&part));
        return Ok(DownloadOutcome {
            path: dest,
            total_bytes: total,
            ranged: probed.accepts_ranges,
        });
    }

    // Resume state? Validated strictly (C04/C05): URL identity (userinfo
    // stripped, as persisted), total, validator identity, well-formed
    // merged ranges, and a .part at least as long as the furthest
    // claimed byte. Anything else restarts cleanly.
    let existing_sidecar = if dest.exists() && !opts.overwrite {
        // A finished file with the same name blocks a fresh download.
        return Err(EngineError::FileExists(
            dest.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "download".into()),
        ));
    } else {
        Sidecar::load(&part)
    };
    let mut completed: Vec<Segment> = Vec::new();
    if let Some(sc) = &existing_sidecar {
        // Resume requires a matching validator: with neither ETag
        // nor Last-Modified on both sides, same-size different
        // content would splice silently, so restart cleanly.
        // A weak ETag is not a validator (RFC 9110 If-Range rules).
        let strong = |e: &Option<String>| {
            e.as_deref()
                .filter(|v| !v.trim_start().starts_with("W/"))
                .map(str::to_owned)
        };
        let validator_ok = match (strong(&sc.etag), strong(&probed.etag)) {
            (Some(old), Some(new)) => old == new,
            _ => match (&sc.last_modified, &probed.last_modified) {
                (Some(old), Some(new)) => old == new,
                _ => false,
            },
        };
        if sc.url == util::strip_url_userinfo(&url)
            && sc.total == probed.total
            && part.exists()
            && validator_ok
        {
            if let Some(merged) =
                validate_completed(&sc.completed, probed.total.unwrap_or(u64::MAX))
            {
                let max_end = merged.iter().map(|s| s.end).max().unwrap_or(0);
                let part_len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                // A complete-claiming sidecar next to an existing dest
                // (overwrite run) is leftover publication state, not
                // proof the current server bytes are on disk (C25):
                // refetch rather than republishing stale bytes.
                let claims_complete = probed
                    .total
                    .is_some_and(|t| t > 0 && merged == [Segment::new(0, t)]);
                if part_len >= max_end && !(claims_complete && dest.exists()) {
                    completed = merged;
                }
            }
        }
    }
    let resumed_bytes: u64 = completed.iter().map(|s| s.received()).sum();

    // Free-space check (docs/02 §5), whether or not we preallocate:
    // bytes still to write must fit (C26).
    if let Some(need) = probed.total {
        if let Some(have) = util::free_space_bytes(&opts.dest_dir) {
            if need.saturating_sub(resumed_bytes) > have {
                return Err(EngineError::NoSpace { need, have });
            }
        }
    }

    // Open/create the .part file and preallocate when possible.
    let mut file_opts = std::fs::OpenOptions::new();
    file_opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file_opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        file_opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = file_opts.open(&part)?;
    ensure_unlinked_partial(&file)?;
    if let Some(t) = probed.total {
        let current_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if opts.preallocate || !completed.is_empty() {
            // Propagate set_len failure instead of discovering ENOSPC
            // mid-transfer (C26). Also truncates any stale tail (C04).
            file.set_len(t)?;
        } else if current_len > t {
            file.set_len(t)?;
        }
    }

    let host_key = url_host_key(&probed.final_url);
    let target_concurrency = opts
        .connections
        .min(session_host_cap(&host_key).unwrap_or(usize::MAX))
        .max(1);
    let shared = Arc::new(Shared {
        client: download_client_with_proxy_guarded(
            opts.stall_timeout
                .saturating_mul(2)
                .saturating_add(Duration::from_secs(5)),
            opts.proxy.as_deref(),
            url_needs_ssrf_guard(&url),
        )?,
        url: Mutex::new(probed.final_url.clone()),
        final_url: probed.final_url.clone(),
        total,
        total_known: probed.total,
        // Prefer the fresh probe validators, never the stale sidecar's.
        etag: probed.etag.clone(),
        last_modified: probed.last_modified.clone(),
        writer: PositionalWriter::new(file),
        limiter,
        global_bandwidth: opts.global_bandwidth.clone(),
        queue_bandwidth: opts.queue_bandwidth.clone(),
        progress_tx,
        cancel,
        fatal: Mutex::new(None),
        completed: Mutex::new(completed.clone()),
        part_path: part.clone(),
        orig_url: url.clone(),
        last_url_refresh: Mutex::new(None),
        speed: Mutex::new((resumed_bytes, Instant::now(), 0.0)),
        headers: opts.headers.clone(),
        dest_dir: opts.dest_dir.clone(),
        proxy: opts.proxy.clone(),
        host: host_key,
        target_concurrency,
        concurrency_cap: AtomicUsize::new(target_concurrency),
        active_workers: AtomicUsize::new(0),
        retry_after_until: Mutex::new(None),
        worker_stats: Mutex::new(Vec::new()),
        stall_timeout: opts.stall_timeout,
        // Progress includes resumed bytes from the start (C15).
        done_counter: AtomicUsize::new(resumed_bytes as usize),
        inflight_bytes: AtomicUsize::new(0),
    });
    if resumed_bytes > 0 {
        shared.emit_progress(resumed_bytes);
    }

    // Persist initial sidecar so a kill-9 mid-download can resume.
    // Failure is surfaced: proceeding would claim resumability we
    // cannot honor (C06).
    {
        let sc = Sidecar {
            version: Sidecar::VERSION,
            url: url.clone(),
            final_url: probed.final_url.clone(),
            total: probed.total,
            etag: shared.etag.clone(),
            last_modified: shared.last_modified.clone(),
            completed: completed.clone(),
        };
        sc.save(&part)?;
    }

    if probed.total.is_none() || !probed.accepts_ranges || opts.connections == 1 {
        // Single-stream path (unknown length or no range support).
        return download_single(shared, &opts, &probed, part, dest, completed.is_empty());
    }

    // Ranged path: dynamic split planner. Workers ramp adaptively
    // (docs/10 §6): start at min(4, target), grow by one every
    // 500ms while aggregate throughput improves >= 5%.
    let lease = lease_size(total);
    let planner = Arc::new(Planner::new(total, lease, &completed));
    let handles: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let next_wid = Arc::new(AtomicUsize::new(0));
    let initial = shared.target_concurrency.clamp(1, 4);
    for _ in 0..initial {
        spawn_worker(&shared, &planner, &handles, &next_wid, opts.max_retries);
    }
    let controller = {
        let shared = shared.clone();
        let planner = planner.clone();
        let handles = handles.clone();
        let next_wid = next_wid.clone();
        let max_retries = opts.max_retries;
        let controller_shared = shared.clone();
        let shared_err = shared.clone();
        let spawned = std::thread::Builder::new().spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ramp_controller(shared, planner, handles, next_wid, max_retries);
            }));
            if result.is_err() {
                controller_shared.set_fatal(EngineError::Network(
                    "download stopped unexpectedly; retry".into(),
                ));
            }
        });
        match spawned {
            Ok(handle) => Some(handle),
            Err(e) => {
                shared_err.set_fatal(EngineError::Io(e));
                None
            }
        }
    };
    if let Some(controller) = controller {
        let _ = controller.join();
    }
    for jh in handles.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        let _ = jh.join();
    }

    let fatal = shared
        .fatal
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(e) = fatal {
        if matches!(e, EngineError::RangesRefused(_)) && !shared.is_cancelled() {
            // The server refused a ranged request (200 instead of 206):
            // ranges are unsupported, or the validator changed under us
            // (resume state is stale). Restart cleanly as a single
            // stream from byte 0 with fresh state (docs/10 §4).
            shared
                .completed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            shared.done_counter.store(0, Ordering::SeqCst);
            shared.inflight_bytes.store(0, Ordering::SeqCst);
            shared.writer.set_len(0)?;
            let sc = Sidecar {
                version: Sidecar::VERSION,
                url: url.clone(),
                final_url: probed.final_url.clone(),
                total: probed.total,
                etag: shared.etag.clone(),
                last_modified: shared.last_modified.clone(),
                completed: Vec::new(),
            };
            sc.save(&part)?;
            return download_single(shared, &opts, &probed, part, dest, true);
        }
        return Err(e);
    }
    if shared.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    if planner.is_complete() {
        let path = finalize(&shared, &part, &dest, &opts)?;
        return Ok(DownloadOutcome {
            path,
            total_bytes: total,
            ranged: true,
        });
    }
    Err(EngineError::Network("download incomplete".into()))
}

/// True when two paths name the same file (hard-link alias).
#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(_a: &Path, _b: &Path) -> bool {
    false
}

// Cooperating engines serialize all access to the same partial and sidecar,
// including when a previous run unlinks the partial during publication. A
// separate persistent lock file is needed because locking the partial inode
// itself stops protecting the pathname when that inode is unlinked.
struct DestinationLock {
    _file: std::fs::File,
    path: PathBuf,
}

impl Drop for DestinationLock {
    fn drop(&mut self) {
        // Unlink while still holding the lock; the File closes after.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Why locking a destination failed. `InUse` (another download holds
/// the same name) is not a user-facing failure: callers auto-rename
/// to the next `file (n).bin` candidate and try again.
enum LockError {
    InUse,
    Engine(EngineError),
}

impl From<EngineError> for LockError {
    fn from(e: EngineError) -> Self {
        LockError::Engine(e)
    }
}

impl From<std::io::Error> for LockError {
    fn from(e: std::io::Error) -> Self {
        LockError::Engine(EngineError::Io(e))
    }
}

fn lock_destination(dest: &Path) -> Result<DestinationLock, LockError> {
    // Lowercased lock name: on case-insensitive volumes `File.zip` and
    // `file.zip` are one destination and must share one lock (C24).
    let lowered = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // Unicode lowercasing can expand bytes (e.g. 'İ' -> 'i̇'): a
    // 180-byte name can exceed the 255-byte component limit once the
    // suffix is added. Cap the stem and disambiguate with a stable
    // hash of the full lowered name so distinct destinations that
    // share a prefix still get distinct locks.
    let lock_name = if lowered.len() > 200 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in lowered.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let mut cut = 180.min(lowered.len());
        while cut > 0 && !lowered.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}-{hash:016x}.getrix-lock", &lowered[..cut])
    } else {
        format!("{lowered}.getrix-lock")
    };
    let name = dest.with_file_name(lock_name).into_os_string();
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        // Allow unlinking the lock file while we hold it (Drop cleanup).
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    let path = PathBuf::from(name);
    let file = options.open(&path)?;
    ensure_unlinked_partial(&file)?;
    match file.try_lock() {
        Ok(()) => {}
        // Another download is using this name right now: the caller
        // auto-renames instead of surfacing a lock error.
        Err(std::fs::TryLockError::WouldBlock) => return Err(LockError::InUse),
        // Some Android filesystems/runtimes report locking as
        // unsupported; the app is single-process there and the
        // manager already serializes destinations in-process, so
        // proceed rather than failing every download.
        Err(std::fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => {}
        Err(std::fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
            return Err(LockError::InUse);
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(LockError::Engine(EngineError::Io(e))),
    }
    Ok(DestinationLock { _file: file, path })
}

// A crash after hard-link publication may leave the partial name linked to a
// completed file that has since been moved. Never write through that alias.
// Inspect the opened handle (not just the pathname) before preallocation or IO.
#[cfg(unix)]
fn ensure_unlinked_partial(file: &std::fs::File) -> Result<(), EngineError> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(EngineError::Invalid(
            "the partial file in the save folder is not safe to reuse; choose another folder or remove the .part file, then retry".into(),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn ensure_unlinked_partial(file: &std::fs::File) -> Result<(), EngineError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(EngineError::Invalid(
            "the partial file in the save folder is not safe to reuse; choose another folder or remove the .part file, then retry".into(),
        ));
    }
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the handle is borrowed from a live File, and the pointer is
    // writable for the complete structure. Windows initializes it on success.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: successful GetFileInformationByHandle initialized the structure.
    let info = unsafe { info.assume_init() };
    if info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(EngineError::Invalid(
            "the partial file in the save folder is not safe to reuse; choose another folder or remove the .part file, then retry".into(),
        ));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn ensure_unlinked_partial(_file: &std::fs::File) -> Result<(), EngineError> {
    Err(EngineError::Invalid(
        "Getrix cannot verify partial files on this platform; choose another folder, then retry"
            .into(),
    ))
}

fn finalize(
    shared: &Shared,
    part: &Path,
    dest: &Path,
    opts: &DownloadOptions,
) -> Result<PathBuf, EngineError> {
    // Never publish a stale tail beyond the known total (C01/C04).
    if let Some(t) = shared.total_known {
        shared.writer.set_len(t)?;
    }
    shared.writer.sync_all()?;
    #[cfg(feature = "experimental-publication-proof")]
    if let Some(id) = opts.publication_proof_id.as_deref() {
        // Use the actual writer handle, never the replaceable partial path.
        // This remains research-only: evidence cleanup and restart are unwired.
        shared
            .writer
            .with_file(|file| crate::publication::publish_open_file(file, dest, id))?;
        return Ok(dest.to_owned());
    }
    finalize_files(part, dest, opts.overwrite)
}

// With overwrite disabled, an exclusive hard link makes publication atomic and
// prevents a file created after the initial existence check from being clobbered.
// If the name was taken while downloading (a file appeared, or another
// same-name download is publishing), publish under the next auto-rename
// candidate `file (1).bin` instead of failing after a full transfer.
// Filesystems without hard-link support fail closed, preserving part and journal.
// Once linked, the destination is published; cleanup failures must not turn a
// successful publication into a retry that could overwrite or duplicate it.
// This is not a durable ownership proof or a complete power-loss protocol.
fn finalize_files(part: &Path, dest: &Path, overwrite: bool) -> Result<PathBuf, EngineError> {
    let published: PathBuf = if overwrite {
        std::fs::rename(part, dest)?;
        dest.to_owned()
    } else {
        let parent = dest.parent().unwrap_or_else(|| Path::new("."));
        let filename = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| DEFAULT_FILENAME.to_owned());
        let mut published = None;
        for n in 0..MAX_DEDUPE_ATTEMPTS {
            let candidate = if n == 0 {
                dest.to_owned()
            } else {
                parent.join(dedupe_candidate_name(&filename, n))
            };
            // Renamed candidates need their own lock + availability
            // check so we never publish onto a name another download
            // is actively writing (its .part exists, dest does not).
            let _candidate_lock = if n == 0 {
                None
            } else {
                if !destination_is_available(&candidate, None) {
                    continue;
                }
                match lock_destination(&candidate) {
                    Ok(lock) => Some(lock),
                    Err(LockError::InUse) => continue,
                    Err(LockError::Engine(e)) => return Err(e),
                }
            };
            if cfg!(target_os = "android") {
                // SELinux denies hard links to untrusted_app; rename within
                // the app-private dir is the publication primitive there.
                // The destination lock + single process keep this exclusive.
                if candidate.exists() {
                    continue;
                }
                std::fs::rename(part, &candidate)?;
            } else {
                match std::fs::hard_link(part, &candidate) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e.into()),
                }
                // Cleanup failure leaves .part hard-linked to the published file
                // and a complete sidecar that could republish stale bytes on a
                // later overwrite run (C25): surface it as unconfirmed rather
                // than claiming clean success. (Unix only: on Windows the still
                // open writer handle can legitimately block unlink.)
                #[cfg(unix)]
                std::fs::remove_file(part).map_err(|_| EngineError::PublicationUnconfirmed)?;
                #[cfg(not(unix))]
                let _ = std::fs::remove_file(part);
            }
            published = Some(candidate);
            break;
        }
        match published {
            Some(p) => p,
            None => return Err(EngineError::FileExists(filename)),
        }
    };
    match std::fs::remove_file(Sidecar::sidecar_path(part)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        #[cfg(unix)]
        Err(_) => return Err(EngineError::PublicationUnconfirmed),
        #[cfg(not(unix))]
        Err(_) => {}
    }
    // Fsync the parent directory so the publication name is durable.
    #[cfg(unix)]
    if let Some(parent) = published.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(published)
}

/// Spawns one worker thread and registers its join handle.
fn spawn_worker(
    shared: &Arc<Shared>,
    planner: &Arc<Planner>,
    handles: &Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
    next_wid: &Arc<AtomicUsize>,
    max_retries: u32,
) {
    let wid = next_wid.fetch_add(1, Ordering::SeqCst);
    let stat = Arc::new(WorkerStat::new());
    shared.register_worker(stat.clone());
    let shared_c = shared.clone();
    let shared_d = shared.clone();
    let planner_c = planner.clone();
    shared.active_workers.fetch_add(1, Ordering::SeqCst);
    let stat_c = stat.clone();
    let stat_err = stat_c.clone();
    let spawned = std::thread::Builder::new().spawn(move || {
        // A panicking worker would otherwise lose its planner range
        // and leak the active-worker count, hanging the download
        // forever: fail the download and always run cleanup.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            worker_loop(shared_c.clone(), planner_c, wid, max_retries, stat);
        }));
        if result.is_err() {
            shared_c.set_fatal(EngineError::Network(
                "download stopped unexpectedly; retry".into(),
            ));
        }
        shared_d.unregister_worker(&stat_c);
        shared_d.active_workers.fetch_sub(1, Ordering::SeqCst);
    });
    match spawned {
        Ok(jh) => handles.lock().unwrap_or_else(|e| e.into_inner()).push(jh),
        Err(e) => {
            shared.unregister_worker(&stat_err);
            shared.active_workers.fetch_sub(1, Ordering::SeqCst);
            shared.set_fatal(EngineError::Io(e));
        }
    }
}

/// Adaptive ramp (docs/10 §6): every 500ms, if aggregate throughput
/// improved >= 5% since the last sample and fewer than target
/// workers are active, spawn one more (up to the live cap).
fn ramp_controller(
    shared: Arc<Shared>,
    planner: Arc<Planner>,
    handles: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
    next_wid: Arc<AtomicUsize>,
    max_retries: u32,
) {
    let mut prev_bps = 0.0f64;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        if shared.is_cancelled()
            || shared
                .fatal
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
            || planner.is_complete()
        {
            return;
        }
        let active = shared.active_workers.load(Ordering::SeqCst);
        let target = shared
            .target_concurrency
            .min(shared.concurrency_cap.load(Ordering::SeqCst))
            .max(1);
        if active >= target {
            // Stay alive: a later 429 ramp-down may exit workers and
            // replacements must be respawned (C16).
            continue;
        }
        let cur_bps = shared.aggregate_speed();
        // Respawn unconditionally when below the (possibly halved) cap
        // after workers exited; ramp-gate only growth beyond the
        // initial cohort.
        if active == 0 || should_ramp(prev_bps, cur_bps) {
            spawn_worker(&shared, &planner, &handles, &next_wid, max_retries);
        }
        prev_bps = cur_bps;
    }
}

/// Worker: take ranges, download with retries, steal tails when idle.
fn worker_loop(
    shared: Arc<Shared>,
    planner: Arc<Planner>,
    wid: usize,
    max_retries: u32,
    stat: Arc<WorkerStat>,
) {
    let rng = util::rng_seed(wid);
    loop {
        if shared.is_cancelled() {
            return;
        }
        if shared
            .fatal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return;
        }
        // Ramp-down after 429 halving: only workers ranked beyond the
        // cap exit, so the whole cohort cannot vanish at once (C16).
        let cap = shared.concurrency_cap.load(Ordering::SeqCst);
        if wid >= cap && shared.active_workers.load(Ordering::SeqCst) > cap {
            return;
        }
        shared.wait_retry_after();
        let seg = match planner.take() {
            Some(s) => s,
            None => match planner.split_tail() {
                Some(s) => s,
                None => {
                    if planner.is_complete() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
            },
        };
        stat.reset_range();
        match download_range(&shared, &seg, &rng, max_retries, &stat) {
            Ok(()) => {
                planner.finish(&seg);
                shared.record_completed(seg);
                let done = (shared.done_counter.load(Ordering::SeqCst)
                    + shared.inflight_bytes.load(Ordering::SeqCst))
                    as u64;
                shared.emit_progress(done);
            }
            Err(EngineError::Cancelled) => {
                planner.return_range(seg);
                return;
            }
            Err(EngineError::Replaced) => {
                // Slow worker (docs/10 §6): hand the lease back and
                // re-enter with a fresh connection.
                planner.return_range(seg);
                if !sleep_cancellable(Duration::from_millis(250), &shared.cancel) {
                    return;
                }
                continue;
            }
            Err(e) => {
                shared.set_fatal(e);
                planner.return_range(seg);
                return;
            }
        }
    }
}

/// Downloads one range with retries; writes chunks positionally.
fn download_range(
    shared: &Shared,
    seg: &Segment,
    rng: &AtomicU64,
    max_retries: u32,
    stat: &Arc<WorkerStat>,
) -> Result<(), EngineError> {
    let mut attempt: u32 = 0;
    loop {
        if shared.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        match download_range_once(shared, seg, stat) {
            Ok(()) => return Ok(()),
            Err(RangeOutcome::RetryAfter(dur)) => {
                if attempt >= max_retries {
                    return Err(EngineError::Network("too many retries".into()));
                }
                if !sleep_cancellable(dur, &shared.cancel) {
                    return Err(EngineError::Cancelled);
                }
                attempt += 1;
            }
            Err(RangeOutcome::Retry) => {
                if attempt >= max_retries {
                    return Err(EngineError::Network("too many retries".into()));
                }
                if !sleep_cancellable(util::backoff_duration(attempt, None, rng), &shared.cancel) {
                    return Err(EngineError::Cancelled);
                }
                attempt += 1;
            }
            Err(RangeOutcome::Replaced) => return Err(EngineError::Replaced),
            Err(RangeOutcome::Fatal(e)) => return Err(e),
        }
    }
}

enum RangeOutcome {
    RetryAfter(Duration),
    Retry,
    /// Slow worker: abandon this lease, return it to the planner.
    Replaced,
    Fatal(EngineError),
}

/// Feeds response-body chunks over a channel from a helper thread
/// so the worker can enforce the stall timer with `recv_timeout`
/// (reqwest blocking reads have no per-read timeout). An empty Vec
/// marks EOF; Err(()) marks a read failure. On abandonment the
/// receiver drops and the helper exits after its current read.
fn spawn_reader(resp: reqwest::blocking::Response) -> mpsc::Receiver<Result<Vec<u8>, ()>> {
    let (tx, rx) = mpsc::sync_channel::<Result<Vec<u8>, ()>>(2);
    let _ = std::thread::Builder::new().spawn(move || {
        let mut resp = resp;
        let mut buf = vec![0u8; CHUNK];
        loop {
            match resp.read(&mut buf) {
                Ok(0) => {
                    let _ = tx.send(Ok(Vec::new()));
                    break;
                }
                Ok(n) => {
                    if tx.send(Ok(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = tx.send(Err(()));
                    break;
                }
            }
        }
    });
    rx
}

/// Sends a request on a side thread so cancellation acts promptly even
/// while response headers are outstanding (C12), with a hard header
/// deadline (Medium-5): a server that never finishes its response
/// headers cannot stall the worker forever. The abandoned thread is
/// bounded by the client's connect/TCP timeouts.
fn send_with_cancel<F>(
    shared: &Shared,
    send: F,
) -> Result<reqwest::blocking::Response, RangeOutcome>
where
    F: FnOnce() -> Result<reqwest::blocking::Response, EngineError> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = tx.send(send());
    });
    // Slow first-byte generation is legitimate; a minute-plus of
    // header silence is not. Derived from the stall timer, floored
    // and capped.
    let deadline = Instant::now()
        + shared
            .stall_timeout
            .saturating_mul(2)
            .clamp(Duration::from_secs(30), Duration::from_secs(120));
    loop {
        if shared.is_cancelled() {
            return Err(RangeOutcome::Fatal(EngineError::Cancelled));
        }
        if Instant::now() >= deadline {
            return Err(RangeOutcome::Retry);
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(resp)) => return Ok(resp),
            Ok(Err(_)) => return Err(RangeOutcome::Retry),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(RangeOutcome::Retry),
        }
    }
}

/// Build the send closure for one download request: manual redirect
/// following with downgrade/private-target refusal and custom
/// headers confined to the original host.
fn download_send(
    shared: &Shared,
    extra: Vec<(String, String)>,
) -> impl FnOnce() -> Result<reqwest::blocking::Response, EngineError> + Send + 'static {
    let client = shared.client.clone();
    let url = shared.current_url();
    let headers = shared.headers.clone();
    let guard = url_needs_ssrf_guard(&shared.orig_url);
    move || send_following_redirects(&client, reqwest::Method::GET, &url, &headers, &extra, guard)
}

/// RAII subtraction of in-flight bytes on every exit path (C15).
struct InflightGuard<'a> {
    shared: &'a Shared,
    added: usize,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        self.shared
            .inflight_bytes
            .fetch_sub(self.added, Ordering::SeqCst);
    }
}

fn download_range_once(
    shared: &Shared,
    seg: &Segment,
    stat: &Arc<WorkerStat>,
) -> Result<(), RangeOutcome> {
    let attempt_start = Instant::now();
    shared.wait_retry_after();
    let mut extra = vec![(
        "Range".to_string(),
        format!("bytes={}-{}", seg.start, seg.end - 1),
    )];
    if let Some(etag) = strong_etag(&shared.etag) {
        extra.push(("If-Range".to_string(), etag.to_owned()));
    } else if let Some(lm) = &shared.last_modified {
        extra.push(("If-Range".to_string(), lm.clone()));
    }
    let resp = send_with_cancel(shared, download_send(shared, extra))?;
    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let ra = resp
            .headers()
            .get("Retry-After")
            .and_then(|v| v.to_str().ok())
            .and_then(util::parse_retry_after)
            .unwrap_or(Duration::from_secs(1));
        // docs/10 §6: shared Retry-After pause + cap halving + the
        // per-host session cap learns from this response.
        shared.on_rate_limited(ra);
        return Err(RangeOutcome::RetryAfter(ra));
    }
    if matches!(status.as_u16(), 401 | 403 | 410) && shared.refresh_url() {
        // Signed URL expired mid-download; retry against the fresh one.
        return Err(RangeOutcome::Retry);
    }
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        // Validate Content-Range strictly (C10): it must be present,
        // match the requested range, and agree on the total. A changed
        // response ETag means the content swapped under us.
        let cr = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_owned());
        match cr.as_deref().and_then(util::parse_content_range) {
            Some((s, e, cr_total))
                if s == seg.start
                    && e == seg.end - 1
                    && cr_total.is_none_or(|t| t == shared.total) => {}
            _ => return Err(RangeOutcome::Retry),
        }
        if let (Some(resp_etag), Some(etag)) = (
            resp.headers().get("etag").and_then(|v| v.to_str().ok()),
            shared.etag.as_deref(),
        ) {
            if resp_etag != etag {
                return Err(RangeOutcome::Fatal(EngineError::RangesRefused(
                    status.as_u16(),
                )));
            }
        }
        let mut offset = seg.start;
        let mut remaining = seg.end - seg.start;
        let mut guard = InflightGuard { shared, added: 0 };
        let rx = spawn_reader(resp);
        loop {
            if shared.is_cancelled() {
                return Err(RangeOutcome::Fatal(EngineError::Cancelled));
            }
            if remaining == 0 {
                break;
            }
            match rx.recv_timeout(shared.stall_timeout) {
                Ok(Ok(chunk)) => {
                    if chunk.is_empty() {
                        // EOF before the range completed: retry
                        // (bytes written positionally are harmless).
                        if remaining > 0 {
                            return Err(RangeOutcome::Retry);
                        }
                        break;
                    }
                    let n = (chunk.len() as u64).min(remaining) as usize;
                    if !shared
                        .limiter
                        .consume_until(n as u64, || shared.is_cancelled())
                    {
                        return Err(RangeOutcome::Fatal(EngineError::Cancelled));
                    }
                    for budget in [
                        shared.global_bandwidth.as_ref(),
                        shared.queue_bandwidth.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if !budget.acquire_until(n as u64, || {
                            shared.is_cancelled()
                                || shared
                                    .fatal
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .is_some()
                        }) {
                            return Err(RangeOutcome::Fatal(EngineError::Cancelled));
                        }
                    }
                    shared
                        .writer
                        .write_all_at(offset, &chunk[..n])
                        .map_err(|e| RangeOutcome::Fatal(EngineError::Io(e)))?;
                    offset += n as u64;
                    remaining -= n as u64;
                    shared.inflight_bytes.fetch_add(n, Ordering::SeqCst);
                    guard.added += n;
                    stat.on_chunk(n as u64);
                    shared.emit_progress(
                        (shared.done_counter.load(Ordering::SeqCst)
                            + shared.inflight_bytes.load(Ordering::SeqCst))
                            as u64,
                    );
                    // Slow-worker replacement (docs/10 §6): after 5s
                    // on this lease, bail out if running under 25% of
                    // the median worker speed.
                    if attempt_start.elapsed() >= Duration::from_secs(5)
                        && shared.is_slow_worker(stat)
                    {
                        return Err(RangeOutcome::Replaced);
                    }
                }
                // Read failure or stall timeout: retry the range.
                Ok(Err(())) => return Err(RangeOutcome::Retry),
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(RangeOutcome::Retry),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if remaining > 0 {
                        return Err(RangeOutcome::Retry);
                    }
                    break;
                }
            }
        }
        if remaining == 0 {
            Ok(())
        } else {
            Err(RangeOutcome::Retry)
        }
    } else if status.is_success() {
        // 200 on a ranged request: server ignores ranges or validator
        // changed. Fatal for this attempt; caller falls back to single.
        Err(RangeOutcome::Fatal(EngineError::RangesRefused(
            status.as_u16(),
        )))
    } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE || status.is_server_error() {
        Err(RangeOutcome::Retry)
    } else {
        Err(RangeOutcome::Fatal(EngineError::Http(status.as_u16())))
    }
}

/// Persists the contiguous single-stream prefix [0, offset) to the
/// sidecar so resume survives a restart (C30).
fn persist_single_prefix(shared: &Shared, offset: u64) {
    {
        let mut g = shared.completed.lock().unwrap_or_else(|e| e.into_inner());
        *g = if offset > 0 {
            vec![Segment::new(0, offset)]
        } else {
            Vec::new()
        };
    }
    shared.done_counter.store(offset as usize, Ordering::SeqCst);
    let sidecar = Sidecar {
        version: Sidecar::VERSION,
        url: shared.orig_url.clone(),
        final_url: shared.final_url.clone(),
        total: shared.total_known,
        etag: shared.etag.clone(),
        last_modified: shared.last_modified.clone(),
        completed: if offset > 0 {
            vec![Segment::new(0, offset)]
        } else {
            Vec::new()
        },
    };
    let _ = shared.writer.sync_all();
    let _ = sidecar.save(&shared.part_path);
}

/// Single-stream download (no ranges or unknown length): sequential GET
/// with retries, prefix persistence, strict length/Content-Range
/// validation, and truncation of any stale tail before publication
/// (C01/C02/C03/C30).
fn download_single(
    shared: Arc<Shared>,
    opts: &DownloadOptions,
    probed: &ProbeResult,
    part: PathBuf,
    dest: PathBuf,
    fresh: bool,
) -> Result<DownloadOutcome, EngineError> {
    let _ = fresh;
    let total_known = probed.total;
    // Contiguous completed prefix [0, n) already on disk.
    let mut offset = {
        let g = shared.completed.lock().unwrap_or_else(|e| e.into_inner());
        let mut sorted = g.clone();
        sorted.sort_by_key(|s| s.start);
        let mut cursor = 0u64;
        for s in &sorted {
            if s.start == cursor && s.end > cursor {
                cursor = s.end;
            } else {
                break;
            }
        }
        cursor
    };
    if let Some(t) = total_known {
        offset = offset.min(t);
    }
    let rng = util::rng_seed(0);
    let mut attempt: u32 = 0;
    let mut ranged_response = false;
    // Unknown-length bound (Medium-6): never fill the disk. Cap the
    // body at the free space observed now minus a reserve for the
    // OS/other apps; when free space is unknowable, an absolute
    // 64 GiB ceiling still bounds a runaway stream.
    let unknown_cap: Option<u64> = if total_known.is_none() {
        const RESERVE: u64 = 256 * 1024 * 1024;
        Some(match util::free_space_bytes(&shared.dest_dir) {
            Some(free) => offset.saturating_add(free.saturating_sub(RESERVE)),
            None => 64 * 1024 * 1024 * 1024,
        })
    } else {
        None
    };
    // Outer retry loop; `offset` is the durable prefix length.
    'attempts: loop {
        if shared.is_cancelled() {
            persist_single_prefix(&shared, offset);
            return Err(EngineError::Cancelled);
        }
        // Already-complete prefix: publish without a doomed
        // `Range: bytes=<total>-` request (C03).
        if total_known.is_some_and(|t| offset == t) {
            break 'attempts;
        }
        shared.wait_retry_after();
        let mut extra: Vec<(String, String)> = Vec::new();
        if offset > 0 {
            extra.push(("Range".to_string(), format!("bytes={offset}-")));
            if let Some(etag) = strong_etag(&shared.etag) {
                extra.push(("If-Range".to_string(), etag.to_owned()));
            } else if let Some(lm) = &shared.last_modified {
                extra.push(("If-Range".to_string(), lm.clone()));
            }
        }
        let resp = match send_with_cancel(&shared, download_send(&shared, extra)) {
            Ok(resp) => resp,
            Err(RangeOutcome::Fatal(e)) => {
                persist_single_prefix(&shared, offset);
                return Err(e);
            }
            Err(_) => {
                if attempt >= opts.max_retries {
                    persist_single_prefix(&shared, offset);
                    return Err(EngineError::Network("request failed".into()));
                }
                if !sleep_cancellable(util::backoff_duration(attempt, None, &rng), &shared.cancel) {
                    persist_single_prefix(&shared, offset);
                    return Err(EngineError::Cancelled);
                }
                attempt += 1;
                continue 'attempts;
            }
        };
        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let ra = resp
                .headers()
                .get("Retry-After")
                .and_then(|v| v.to_str().ok())
                .and_then(util::parse_retry_after)
                .unwrap_or(Duration::from_secs(1));
            shared.on_rate_limited(ra);
            if attempt >= opts.max_retries {
                persist_single_prefix(&shared, offset);
                return Err(EngineError::Http(429));
            }
            if !sleep_cancellable(ra, &shared.cancel) {
                persist_single_prefix(&shared, offset);
                return Err(EngineError::Cancelled);
            }
            attempt += 1;
            continue 'attempts;
        }
        if matches!(status.as_u16(), 401 | 403 | 410) && shared.refresh_url() {
            if attempt >= opts.max_retries {
                persist_single_prefix(&shared, offset);
                return Err(EngineError::Http(status.as_u16()));
            }
            attempt += 1;
            continue 'attempts;
        }
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 {
            // Prefix is not resumable at this offset; restart cleanly.
            offset = 0;
            shared.writer.set_len(0)?;
            persist_single_prefix(&shared, 0);
            if attempt >= opts.max_retries {
                return Err(EngineError::Http(416));
            }
            attempt += 1;
            continue 'attempts;
        }
        if !status.is_success() {
            if status.is_server_error() && attempt < opts.max_retries {
                if !sleep_cancellable(util::backoff_duration(attempt, None, &rng), &shared.cancel) {
                    persist_single_prefix(&shared, offset);
                    return Err(EngineError::Cancelled);
                }
                attempt += 1;
                continue 'attempts;
            }
            persist_single_prefix(&shared, offset);
            return Err(EngineError::Http(status.as_u16()));
        }
        // Validate a 206 resume against its Content-Range (C03).
        if status == reqwest::StatusCode::PARTIAL_CONTENT {
            let cr = resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(util::parse_content_range);
            match cr {
                Some((start, _end, cr_total))
                    if cr_total.is_none_or(|t| total_known.is_none_or(|kt| t == kt)) =>
                {
                    if start == offset {
                        ranged_response = true;
                    } else if start == 0 {
                        // Server ignored our start and sent the full
                        // body: write it from byte 0, never shifted.
                        offset = 0;
                        shared.writer.set_len(0)?;
                        ranged_response = true;
                    } else {
                        if attempt >= opts.max_retries {
                            persist_single_prefix(&shared, offset);
                            return Err(EngineError::Network(
                                "server returned a mismatched Content-Range".into(),
                            ));
                        }
                        attempt += 1;
                        continue 'attempts;
                    }
                }
                _ => {
                    if attempt >= opts.max_retries {
                        persist_single_prefix(&shared, offset);
                        return Err(EngineError::Network(
                            "server returned an invalid Content-Range".into(),
                        ));
                    }
                    attempt += 1;
                    continue 'attempts;
                }
            }
        } else {
            // Full body: restart from zero and truncate any stale tail
            // from a previous attempt, even when offset was already 0
            // (C01).
            offset = 0;
            shared.writer.set_len(0)?;
            ranged_response = false;
        }
        // Body loop for this attempt.
        let rx = spawn_reader(resp);
        let mut since_persist: u64 = 0;
        let outcome: Result<(), EngineError> = 'body: loop {
            if shared.is_cancelled() {
                break 'body Err(EngineError::Cancelled);
            }
            match rx.recv_timeout(shared.stall_timeout) {
                Ok(Ok(chunk)) => {
                    if chunk.is_empty() {
                        break 'body Ok(());
                    }
                    let mut write = &chunk[..];
                    if let Some(t) = total_known {
                        let remaining = t.saturating_sub(offset);
                        if (chunk.len() as u64) > remaining {
                            // Oversized body (C02): never publish it.
                            // Discard the prefix so a later run cannot
                            // finalize the capped bytes either.
                            let _ = shared.writer.set_len(0);
                            persist_single_prefix(&shared, 0);
                            return Err(EngineError::Network(
                                "server sent more bytes than the probed total".into(),
                            ));
                        }
                        write = &chunk[..remaining.min(chunk.len() as u64) as usize];
                    }
                    if let Some(cap) = unknown_cap {
                        if offset.saturating_add(write.len() as u64) > cap {
                            persist_single_prefix(&shared, offset);
                            return Err(EngineError::NoSpace {
                                need: offset.saturating_add(write.len() as u64),
                                have: cap,
                            });
                        }
                    }
                    let n = write.len() as u64;
                    if !shared.limiter.consume_until(n, || shared.is_cancelled()) {
                        break 'body Err(EngineError::Cancelled);
                    }
                    for budget in [
                        shared.global_bandwidth.as_ref(),
                        shared.queue_bandwidth.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if !budget.acquire(n, &shared.cancel) {
                            break 'body Err(EngineError::Cancelled);
                        }
                    }
                    if let Err(e) = shared.writer.write_all_at(offset, write) {
                        break 'body Err(EngineError::Io(e));
                    }
                    offset += n;
                    since_persist += n;
                    if since_persist >= 4 * 1024 * 1024 {
                        since_persist = 0;
                        persist_single_prefix(&shared, offset);
                    }
                    shared.emit_progress(offset);
                }
                Ok(Err(())) => {
                    break 'body Err(EngineError::Network("read failed".into()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    break 'body Err(EngineError::Network("download stalled".into()));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break 'body Ok(()),
            }
        };
        match outcome {
            Ok(()) => {
                if let Some(t) = total_known {
                    if offset < t {
                        // Clean EOF short of the probed total is a
                        // truncated body, not success (C02): resume.
                        persist_single_prefix(&shared, offset);
                        if attempt >= opts.max_retries {
                            return Err(EngineError::Network(format!(
                                "truncated body: got {offset} of {t} bytes"
                            )));
                        }
                        if !sleep_cancellable(
                            util::backoff_duration(attempt, None, &rng),
                            &shared.cancel,
                        ) {
                            return Err(EngineError::Cancelled);
                        }
                        attempt += 1;
                        continue 'attempts;
                    }
                }
                break 'attempts;
            }
            Err(EngineError::Cancelled) => {
                persist_single_prefix(&shared, offset);
                return Err(EngineError::Cancelled);
            }
            Err(e) => {
                persist_single_prefix(&shared, offset);
                // Disk-full/permission/missing destination cannot be
                // fixed by re-reading the body: fail promptly.
                if attempt >= opts.max_retries
                    || matches!(&e, EngineError::Io(io) if crate::error::io_is_fatal(io))
                {
                    return Err(e);
                }
                if !sleep_cancellable(util::backoff_duration(attempt, None, &rng), &shared.cancel) {
                    return Err(EngineError::Cancelled);
                }
                attempt += 1;
                continue 'attempts;
            }
        }
    }
    // Unknown-length bodies: truncate any stale tail past what we wrote.
    if total_known.is_none() {
        shared.writer.set_len(offset)?;
    }
    persist_single_prefix(&shared, offset);
    let path = finalize(&shared, &part, &dest, opts)?;
    Ok(DownloadOutcome {
        path,
        total_bytes: offset,
        ranged: ranged_response,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpListener;

    #[test]
    fn host_key_ipv6_and_port() {
        assert_eq!(url_host_key("http://[::1]:8080/f"), "http://::1:8080");
        assert_eq!(
            url_host_key("https://Example.com/f"),
            "https://example.com:443"
        );
        assert_ne!(
            url_host_key("http://example.com/f"),
            url_host_key("https://example.com:8443/f")
        );
    }

    #[test]
    fn weak_etag_not_used_for_if_range() {
        assert_eq!(strong_etag(&Some("W/\"abc\"".into())), None);
        assert_eq!(strong_etag(&Some("\"abc\"".into())), Some("\"abc\""));
    }

    /// Minimal HTTP/1.1 server: handler maps request text to a raw
    /// response. Returns the base URL.
    fn serve<F>(handler: F) -> String
    where
        F: Fn(&str) -> Vec<u8> + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let handler = handler.clone();
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            Err(_) => break,
                        }
                    }
                    let request = String::from_utf8_lossy(&buf).into_owned();
                    let response = handler(&request);
                    let _ = stream.write_all(&response);
                    let _ = stream.flush();
                });
            }
        });
        format!("http://{addr}")
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "getrix-dl-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn opts(dir: &Path) -> DownloadOptions {
        DownloadOptions {
            connections: 1,
            dest_dir: dir.to_owned(),
            filename: Some("file.bin".into()),
            max_retries: 0,
            stall_timeout: Duration::from_secs(2),
            ..Default::default()
        }
    }

    #[test]
    fn single_stream_stale_tail_not_published() {
        let base = serve(|req| {
            if req.starts_with("HEAD") {
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec()
            }
        });
        let dir = temp_dir("stale");
        std::fs::write(dir.join("file.bin.part"), b"12345678").unwrap();
        let outcome = start(&format!("{base}/file.bin"), opts(&dir))
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(outcome.total_bytes, 5);
        assert_eq!(std::fs::read(dir.join("file.bin")).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_stream_truncated_body_errors() {
        let base = serve(|req| {
            if req.starts_with("HEAD") {
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                // Declares 4 (probe) / sends 4 against a probed total of 10.
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nhell".to_vec()
            }
        });
        let dir = temp_dir("trunc");
        let result = start(&format!("{base}/file.bin"), opts(&dir))
            .unwrap()
            .wait();
        assert!(result.is_err(), "{result:?}");
        assert!(!dir.join("file.bin").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_stream_bad_content_range_restarts_from_zero() {
        let base = serve(|req| {
            if req.starts_with("HEAD") {
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n".to_vec()
            } else if req.to_ascii_lowercase().contains("range: bytes=5-") {
                // Buggy server: 206 from byte 0 with the full body.
                b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/10\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhelloWORLD".to_vec()
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhelloWORLD"
                    .to_vec()
            }
        });
        let dir = temp_dir("badcr");
        std::fs::write(dir.join("file.bin.part"), b"hello").unwrap();
        let mut sc = Sidecar::new(
            &format!("{base}/file.bin"),
            &format!("{base}/file.bin"),
            Some(10),
            Some("\"v1\"".into()),
            None,
        );
        sc.completed = vec![Segment::new(0, 5)];
        sc.save(&dir.join("file.bin.part")).unwrap();
        let outcome = start(&format!("{base}/file.bin"), opts(&dir))
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(outcome.total_bytes, 10);
        assert_eq!(std::fs::read(dir.join("file.bin")).unwrap(), b"helloWORLD");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn head_without_accept_ranges_still_uses_ranges() {
        let base = serve(|req| {
            if req.starts_with("HEAD") {
                // No Accept-Ranges on HEAD (C09).
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n".to_vec()
            } else if req.to_ascii_lowercase().contains("range: bytes=0-0") {
                b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/10\r\nContent-Length: 1\r\nConnection: close\r\n\r\nh".to_vec()
            } else if req.to_ascii_lowercase().contains("range: bytes=0-9") {
                b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/10\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhelloWORLD".to_vec()
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhelloWORLD"
                    .to_vec()
            }
        });
        let dir = temp_dir("ranges");
        let mut o = opts(&dir);
        o.connections = 2;
        let outcome = start(&format!("{base}/file.bin"), o)
            .unwrap()
            .wait()
            .unwrap();
        assert!(outcome.ranged);
        assert_eq!(std::fs::read(dir.join("file.bin")).unwrap(), b"helloWORLD");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dedupe_candidate_names() {
        assert_eq!(dedupe_candidate_name("file.bin", 0), "file.bin");
        assert_eq!(dedupe_candidate_name("file.bin", 1), "file (1).bin");
        assert_eq!(dedupe_candidate_name("file.bin", 2), "file (2).bin");
        assert_eq!(dedupe_candidate_name("file (1).bin", 1), "file (2).bin");
        assert_eq!(
            dedupe_candidate_name("archive.tar.gz", 1),
            "archive.tar (1).gz"
        );
        assert_eq!(dedupe_candidate_name("README", 1), "README (1)");
        assert_eq!(dedupe_candidate_name(".hidden", 1), ".hidden (1)");
    }

    #[test]
    fn unique_filename_skips_finished_and_foreign_partial() {
        let dir = temp_dir("unique");
        std::fs::write(dir.join("file.bin"), b"old").unwrap();
        std::fs::write(dir.join("file (1).bin"), b"older").unwrap();
        assert_eq!(
            unique_destination_filename(&dir, "file.bin", Some("http://x/file.bin")),
            "file (2).bin"
        );
        // Another download's resume state is preserved, not clobbered.
        std::fs::write(dir.join("song.mp3.part"), b"123").unwrap();
        Sidecar::new(
            "http://other/song.mp3",
            "http://other/song.mp3",
            Some(3),
            None,
            None,
        )
        .save(&dir.join("song.mp3.part"))
        .unwrap();
        assert_eq!(
            unique_destination_filename(&dir, "song.mp3", Some("http://x/song.mp3")),
            "song (1).mp3"
        );
        // Own resume state keeps the name so retry/resume works.
        assert_eq!(
            unique_destination_filename(&dir, "song.mp3", Some("http://other/song.mp3")),
            "song.mp3"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_destination_auto_renames_instead_of_failing() {
        let base = serve(|req| {
            if req.starts_with("HEAD") {
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec()
            }
        });
        let dir = temp_dir("rename");
        std::fs::write(dir.join("file.bin"), b"previous").unwrap();
        let outcome = start(&format!("{base}/file.bin"), opts(&dir))
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(outcome.path, dir.join("file (1).bin"));
        assert_eq!(std::fs::read(dir.join("file.bin")).unwrap(), b"previous");
        assert_eq!(std::fs::read(dir.join("file (1).bin")).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_destination_auto_renames_instead_of_wouldblock() {
        // A same-name download already running holds the destination
        // lock; the second download must rename, never surface the
        // old `destination is in use … (WouldBlock)` failure.
        let base = serve(|req| {
            if req.starts_with("HEAD") {
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec()
            }
        });
        let dir = temp_dir("locked");
        let _held = match lock_destination(&dir.join("file.bin")) {
            Ok(lock) => lock,
            Err(_) => panic!("test lock should succeed"),
        };
        let outcome = start(&format!("{base}/file.bin"), opts(&dir))
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(outcome.path, dir.join("file (1).bin"));
        assert_eq!(std::fs::read(dir.join("file (1).bin")).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn publish_race_auto_renames() {
        let dir = temp_dir("publish-race");
        std::fs::write(dir.join("file.bin"), b"taken mid-download").unwrap();
        std::fs::write(dir.join("file.bin.part"), b"hello").unwrap();
        let published =
            finalize_files(&dir.join("file.bin.part"), &dir.join("file.bin"), false).unwrap();
        assert_eq!(published, dir.join("file (1).bin"));
        assert_eq!(std::fs::read(&published).unwrap(), b"hello");
        assert_eq!(
            std::fs::read(dir.join("file.bin")).unwrap(),
            b"taken mid-download"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_during_headers_is_prompt() {
        let base = serve(|_req| {
            std::thread::sleep(Duration::from_secs(5));
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec()
        });
        let dir = temp_dir("cancel");
        let running = start(&format!("{base}/file.bin"), opts(&dir)).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let began = Instant::now();
        running.handle.cancel();
        let result = running.wait();
        assert!(matches!(result, Err(EngineError::Cancelled)), "{result:?}");
        assert!(began.elapsed() < Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
