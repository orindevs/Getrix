//! Accelerated mode (docs/06 §1): yt-dlp only extracts; for plain
//! progressive HTTPS formats our segmented engine downloads the
//! media files directly and ffmpeg merges audio+video. Any engine
//! failure (URL expired, ranges refused, headers rejected) falls
//! back to a Delegate job automatically.

use crate::delegate::{lock, lock_arc, DelegateJob, JobSpec, Stage};
use crate::error::ErrorKind;
use crate::model::{Format, Progress};
use crate::probe::{url_host, validate_media_url, validate_public_host};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Everything an Accelerated job needs beyond the shared JobSpec.
#[derive(Clone)]
pub struct AcceleratedParams {
    /// yt-dlp binary, used only if the job falls back to Delegate.
    pub binary: PathBuf,
    /// Managed ffmpeg binary for merging, when available.
    pub ffmpeg: Option<PathBuf>,
    /// Page title (output naming), when the probe reported one.
    pub title: Option<String>,
    /// Page/media id (output naming), when reported.
    pub media_id: Option<String>,
}

struct AccInner {
    id: String,
    spec: JobSpec,
    stage: Stage,
    progress: Progress,
    final_path: Option<PathBuf>,
    error: Option<ErrorKind>,
    log: VecDeque<String>,
    pause_requested: bool,
    resume_requested: bool,
    fell_back: bool,
}

impl AccInner {
    fn log_line(&mut self, line: String) {
        if self.log.len() >= 200 {
            self.log.pop_front();
        }
        self.log.push_back(crate::error::redact(&line));
    }

    fn set_stage(&mut self, stage: Stage) {
        self.stage = stage;
    }

    fn fail(&mut self, kind: ErrorKind, detail: &str) {
        self.error = Some(kind);
        self.stage = Stage::Failed;
        self.log_line(format!("{kind:?}: {detail}"));
    }
}

/// One Accelerated job: engine downloads on a worker thread,
/// Delegate fallback when the direct path fails. Snapshots are
/// taken from shared state, mirroring DelegateJob's surface.
pub struct AcceleratedJob {
    inner: Arc<Mutex<AccInner>>,
    cancelled: Arc<AtomicBool>,
}

impl AcceleratedJob {
    /// Creates the job and starts its worker thread. `formats` are
    /// the chosen formats (1 muxed, or video+audio) with direct
    /// URLs from a cached probe.
    pub fn start(
        id: String,
        spec: JobSpec,
        formats: Vec<Format>,
        params: AcceleratedParams,
    ) -> Self {
        let inner = Arc::new(Mutex::new(AccInner {
            id: id.clone(),
            spec,
            stage: Stage::Queued,
            progress: Progress::default(),
            final_path: None,
            error: None,
            log: VecDeque::new(),
            pause_requested: false,
            resume_requested: false,
            fell_back: false,
        }));
        let cancelled = Arc::new(AtomicBool::new(false));
        let thread_inner = inner.clone();
        let thread_cancelled = cancelled.clone();
        let panic_inner = inner.clone();
        let spawned = std::thread::Builder::new().spawn(move || {
            // A panicking worker must not leave the job non-terminal
            // forever, holding one of the two media slots.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_job(thread_inner, thread_cancelled, formats, params);
            }));
            if result.is_err() {
                let mut g = lock_arc(&panic_inner);
                if !matches!(g.stage, Stage::Done | Stage::Failed | Stage::Cancelled) {
                    g.fail(ErrorKind::Generic, "media worker stopped unexpectedly");
                }
            }
        });
        if spawned.is_err() {
            lock_arc(&inner).fail(ErrorKind::Generic, "could not start media worker");
        }
        AcceleratedJob { inner, cancelled }
    }

    pub fn is_running(&self) -> bool {
        // The cap slot is held until the worker reaches a terminal
        // stage, even after cancel is requested (ffmpeg/engine may
        // still be writing) (C9).
        let g = lock(&self.inner);
        !matches!(g.stage, Stage::Done | Stage::Failed | Stage::Cancelled)
    }

    /// Pause is honored by the worker thread at the next poll tick
    /// (engine cancel → sidecar persists → resume continues).
    pub fn pause(&self) {
        let mut g = lock(&self.inner);
        if !matches!(g.stage, Stage::Done | Stage::Failed | Stage::Cancelled) {
            g.pause_requested = true;
            g.resume_requested = false;
        }
    }

    pub fn resume(&self) {
        let mut g = lock(&self.inner);
        if matches!(g.stage, Stage::Done | Stage::Failed | Stage::Cancelled) {
            return;
        }
        g.resume_requested = true;
        g.pause_requested = false;
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let mut g = lock(&self.inner);
        g.pause_requested = false;
        g.resume_requested = false;
    }

    pub fn snapshot(&self) -> crate::delegate::JobSnapshot {
        let g = lock(&self.inner);
        let mut progress = g.progress.clone();
        // Unknown total (common for Instagram progressive formats):
        // keep overall_percent None so the card shows bytes/speed
        // with an indeterminate bar instead of a stuck 0%.
        progress.overall_percent = match g.stage {
            Stage::Done => Some(100.0),
            Stage::Merging => Some(97.0),
            Stage::PostProcessing => Some(99.0),
            Stage::Queued | Stage::Extracting => Some(progress.overall_percent.unwrap_or(0.0)),
            _ => progress.overall_percent,
        };
        progress.phase = Some(match g.stage {
            Stage::Merging => "Merging".to_string(),
            Stage::PostProcessing => "Finishing".to_string(),
            Stage::DownloadingAudio => "Downloading audio".to_string(),
            Stage::DownloadingVideo => "Downloading video".to_string(),
            Stage::Done => "Done".to_string(),
            Stage::Paused => "Paused".to_string(),
            _ => progress
                .phase
                .clone()
                .unwrap_or_else(|| "Checking link".to_string()),
        });
        let (error_kind, error_message, error_action) = match &g.error {
            Some(kind) => (
                Some(kind.code().to_string()),
                Some(kind.message().to_string()),
                Some(kind.action().to_string()),
            ),
            None => (None, None, None),
        };
        crate::delegate::JobSnapshot {
            mode: "accelerated".to_string(),
            id: g.id.clone(),
            url: g.spec.url.clone(),
            state: g.stage.as_str().to_string(),
            progress,
            final_path: g.final_path.clone(),
            error_kind,
            error_message,
            error_action,
            log_tail: g.log.iter().cloned().collect(),
            format_selector: g.spec.format_selector.clone(),
            cookies_mode: g.spec.cookies.describe(),
            output_dir: g.spec.output_dir.clone(),
            detached_running: false,
            can_resume: g.stage == crate::delegate::Stage::Paused,
            warnings: g.spec.warnings(),
            private: g.spec.private,
            speed_limit_bps: g.spec.speed_limit_bps,
            title: g.spec.title.clone(),
            thumbnail: g.spec.thumbnail.clone(),
            site_name: g
                .spec
                .site_name
                .clone()
                .or_else(|| Some(crate::model::site_name_for_url(&g.spec.url))),
        }
    }
}

fn is_cancelled(flag: &AtomicBool) -> bool {
    flag.load(Ordering::SeqCst)
}

fn take_pause(inner: &Arc<Mutex<AccInner>>) -> bool {
    let mut g = lock_arc(inner);
    if g.pause_requested {
        g.pause_requested = false;
        true
    } else {
        false
    }
}

/// Parks the worker while paused. Returns false when cancelled.
fn wait_while_paused(inner: &Arc<Mutex<AccInner>>, flag: &AtomicBool) -> bool {
    loop {
        if is_cancelled(flag) {
            return false;
        }
        {
            let g = lock_arc(inner);
            if g.resume_requested {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn cleanup_temp(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

fn run_job(
    inner: Arc<Mutex<AccInner>>,
    cancelled: Arc<AtomicBool>,
    formats: Vec<Format>,
    params: AcceleratedParams,
) {
    let (spec, output_dir, job_id) = {
        let g = lock_arc(&inner);
        (g.spec.clone(), g.spec.output_dir.clone(), g.id.clone())
    };

    if formats.is_empty() || formats.len() > 4 {
        // Never index an empty download list (C9): fail cleanly and
        // free the cap slot instead of panicking the worker.
        lock_arc(&inner).fail(ErrorKind::Generic, "no formats selected");
        return;
    }
    if let Err(e) = spec.validate() {
        lock_arc(&inner).fail(ErrorKind::Generic, &e.to_string());
        return;
    }

    // Cases the engine path cannot do (C3): merging without ffmpeg,
    // audio extraction/conversion, or options the engine would
    // silently ignore — proxy (privacy!), browser/file cookies,
    // subtitles, thumbnail embedding, chapter splitting, and a
    // non-default fragment concurrency. All fall back to Delegate.
    let needs_merge = formats.len() > 1;
    let needs_convert = spec.audio_format.is_some() && formats.len() == 1;
    let unsupported: Option<&str> = if spec.proxy.is_some() {
        Some("a proxy is configured")
    } else if matches!(
        spec.cookies,
        crate::probe::CookiesMode::Browser(_) | crate::probe::CookiesMode::File(_)
    ) {
        Some("browser/file cookies need yt-dlp")
    } else if spec.write_subtitles {
        Some("subtitles need yt-dlp")
    } else if spec.embed_thumbnail {
        Some("thumbnail embedding needs yt-dlp")
    } else if spec.split_chapters {
        Some("chapter splitting needs yt-dlp")
    } else if spec.concurrent_fragments != 4 {
        Some("custom fragment concurrency needs yt-dlp")
    } else {
        None
    };
    if (needs_merge && params.ffmpeg.is_none()) || needs_convert || unsupported.is_some() {
        let why = if let Some(why) = unsupported {
            why
        } else if needs_merge {
            "merging needs ffmpeg, which is not installed"
        } else {
            "audio conversion needs yt-dlp post-processing"
        };
        lock_arc(&inner).log_line(format!("Accelerated unavailable ({why}); using Delegate"));
        fallback(inner.clone(), &cancelled, &params);
        return;
    }

    let temp_dir = output_dir
        .join(".getrix-accel")
        .join(sanitize_component(&job_id));
    if std::fs::create_dir_all(&temp_dir).is_err() {
        fallback(inner.clone(), &cancelled, &params);
        return;
    }

    // Download each format with the segmented engine.
    let mut downloaded: Vec<PathBuf> = Vec::new();
    let mut completed_bytes: u64 = 0;
    let mut total_bytes: Option<u64> = if formats.iter().all(|f| f.size_bytes().is_some()) {
        Some(
            formats
                .iter()
                .filter_map(|f| f.size_bytes())
                .fold(0u64, u64::saturating_add),
        )
    } else {
        None
    };
    for (idx, format) in formats.iter().enumerate() {
        let stage = if format.has_video() && formats.len() > 1 {
            Stage::DownloadingVideo
        } else if formats.len() > 1 {
            Stage::DownloadingAudio
        } else if format.has_video() {
            Stage::DownloadingVideo
        } else {
            Stage::DownloadingAudio
        };
        lock_arc(&inner).set_stage(stage);
        match download_format(
            &inner,
            &cancelled,
            &spec,
            format,
            &temp_dir,
            completed_bytes,
            total_bytes,
        ) {
            Ok(path) => {
                completed_bytes = completed_bytes
                    .saturating_add(std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0));
                downloaded.push(path);
            }
            Err(AccelFail::Cancelled) => {
                lock_arc(&inner).set_stage(Stage::Cancelled);
                cleanup_temp(&temp_dir);
                return;
            }
            Err(AccelFail::Failed(reason)) => {
                lock_arc(&inner).log_line(format!(
                    "Accelerated download failed ({reason}); falling back to Delegate"
                ));
                cleanup_temp(&temp_dir);
                fallback(inner.clone(), &cancelled, &params);
                return;
            }
            Err(AccelFail::Paused) => {
                // download_format only returns Paused via its inner
                // pause loop; unreachable here, kept for exhaustiveness.
                lock_arc(&inner).set_stage(Stage::Paused);
                cleanup_temp(&temp_dir);
                fallback(inner.clone(), &cancelled, &params);
                return;
            }
        }
        let _ = idx;
    }
    let _ = &mut total_bytes;

    if is_cancelled(&cancelled) {
        lock_arc(&inner).set_stage(Stage::Cancelled);
        cleanup_temp(&temp_dir);
        return;
    }

    // Merge (ffmpeg) or move the single file into place. The final
    // name is uniquified rather than overwriting an existing file,
    // and cancel/pause are honoured during the merge (C9).
    let ext = final_ext(&spec, &formats);
    let final_name = render_template(
        &spec.output_template,
        params.title.as_deref(),
        params.media_id.as_deref(),
        &ext,
    );
    let Some(final_path) = uniquified_path(&output_dir, &final_name) else {
        lock_arc(&inner).fail(
            ErrorKind::DiskOrPermission,
            "a file with this name already exists in the save folder",
        );
        cleanup_temp(&temp_dir);
        return;
    };
    let result: Result<PathBuf, AccelFail> = if downloaded.len() > 1 {
        let ffmpeg = params.ffmpeg.clone().unwrap_or_default();
        loop {
            lock_arc(&inner).set_stage(Stage::Merging);
            let merged_tmp = temp_dir.join("merged.tmp");
            match merge_with_ffmpeg(&ffmpeg, &downloaded, &merged_tmp, &inner, &cancelled) {
                Ok(()) => break publish_file(&merged_tmp, &final_path),
                Err(AccelFail::Paused) => {
                    lock_arc(&inner).set_stage(Stage::Paused);
                    if !wait_while_paused(&inner, &cancelled) {
                        break Err(AccelFail::Cancelled);
                    }
                }
                Err(other) => break Err(other),
            }
        }
    } else {
        publish_file(&downloaded[0], &final_path)
    };
    match result {
        Ok(published) if is_cancelled(&cancelled) => {
            // Cancel landed during merge/publish: remove the output
            // rather than reporting Done for a cancelled job.
            let _ = std::fs::remove_file(&published);
            lock_arc(&inner).set_stage(Stage::Cancelled);
            cleanup_temp(&temp_dir);
        }
        Ok(published) => {
            let mut g = lock_arc(&inner);
            g.final_path = Some(published);
            g.set_stage(Stage::Done);
            drop(g);
            cleanup_temp(&temp_dir);
        }
        Err(AccelFail::Cancelled) => {
            lock_arc(&inner).set_stage(Stage::Cancelled);
            cleanup_temp(&temp_dir);
        }
        Err(AccelFail::Paused) => {
            lock_arc(&inner).set_stage(Stage::Paused);
            cleanup_temp(&temp_dir);
        }
        Err(AccelFail::Failed(e)) => {
            lock_arc(&inner).fail(ErrorKind::FfmpegMissing, &e);
            cleanup_temp(&temp_dir);
        }
    }
}

/// First non-existing `dir/name`, `dir/name (1).ext`, … (C9).
fn uniquified_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return Some(candidate);
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name.to_string(), String::new()),
    };
    (1..=100).find_map(|n| {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        (!candidate.exists()).then_some(candidate)
    })
}

/// Move `src` to `dst` without overwriting: hard-link (atomic
/// no-replace on the same filesystem) then unlink the source, with
/// a rename fallback only when linking is impossible and `dst`
/// still does not exist. If the name was taken after uniquifying,
/// publish under the next `name (n).ext` instead of failing.
/// Returns the path actually published.
fn publish_file(src: &Path, dst: &Path) -> Result<PathBuf, AccelFail> {
    let dir = dst.parent().unwrap_or_else(|| Path::new("."));
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for attempt in 0..=100 {
        let candidate = if attempt == 0 {
            dst.to_owned()
        } else {
            match uniquified_path(dir, &name) {
                Some(p) => p,
                None => {
                    return Err(AccelFail::Failed(
                        "a file with this name already exists in the save folder".into(),
                    ))
                }
            }
        };
        match std::fs::hard_link(src, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(src);
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) if !candidate.exists() => {
                return std::fs::rename(src, &candidate)
                    .map(|()| candidate)
                    .map_err(|e| AccelFail::Failed(e.to_string()));
            }
            Err(_) => continue,
        }
    }
    Err(AccelFail::Failed(
        "a file with this name already exists in the save folder".into(),
    ))
}

enum AccelFail {
    Cancelled,
    Paused,
    Failed(String),
}

/// Downloads one format via the segmented engine into the temp dir,
/// honoring pause/cancel flags. Resume after pause re-enters the
/// engine, which continues from the `.part` sidecar.
fn download_format(
    inner: &Arc<Mutex<AccInner>>,
    cancelled: &AtomicBool,
    spec: &JobSpec,
    format: &Format,
    temp_dir: &Path,
    completed_bytes: u64,
    total_bytes: Option<u64>,
) -> Result<PathBuf, AccelFail> {
    let url = format
        .url
        .clone()
        .ok_or_else(|| AccelFail::Failed("format has no direct URL".to_string()))?;
    // Extractor-supplied URL: same scheme/host policy as page URLs,
    // so a hostile extractor cannot aim the engine at LAN services
    // or non-http schemes (C3).
    validate_media_url(&url).map_err(|e| AccelFail::Failed(e.to_string()))?;
    let ext = format.ext.clone().unwrap_or_else(|| "bin".to_string());
    let fid = format
        .format_id
        .clone()
        .unwrap_or_else(|| "fmt".to_string());
    let filename = format!("{}.{}", sanitize_component(&fid), sanitize_component(&ext));
    let final_temp = temp_dir.join(&filename);

    let mut headers: Vec<(String, String)> = Vec::new();
    if let Some(map) = format.extra.get("http_headers").and_then(|v| v.as_object()) {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                headers.push((k.clone(), s.to_string()));
            }
        }
    }
    if let crate::probe::CookiesMode::Header(cookie) = &spec.cookies {
        // Only send the page's session cookie to the page host or its
        // subdomains — never to an arbitrary extractor-named host (C3).
        if cookie_host_allowed(&spec.url, &url) {
            headers.push(("Cookie".to_string(), cookie.clone()));
        }
    }

    loop {
        if is_cancelled(cancelled) {
            return Err(AccelFail::Cancelled);
        }
        let opts = dm_engine::DownloadOptions {
            connections: 4,
            dest_dir: temp_dir.to_path_buf(),
            filename: Some(filename.clone()),
            overwrite: false,
            headers: headers.clone(),
            ..dm_engine::DownloadOptions::default()
        };
        let mut running =
            dm_engine::start(&url, opts).map_err(|e| AccelFail::Failed(e.to_string()))?;
        // Poll loop: mirror progress, honor pause/cancel.
        let outcome = loop {
            if let Some(progress) = running.handle.latest_progress() {
                let mut g = lock_arc(inner);
                // Format size is often unknown (Instagram); the
                // engine probe usually knows the real total.
                let effective_total = total_bytes
                    .or_else(|| progress.total.map(|t| completed_bytes.saturating_add(t)));
                g.progress = Progress {
                    downloaded_bytes: Some(completed_bytes.saturating_add(progress.downloaded)),
                    total_bytes: effective_total,
                    total_bytes_estimate: None,
                    speed: Some(progress.speed_bps),
                    eta_seconds: progress.eta_secs,
                    fragment_index: None,
                    fragment_count: None,
                    filename: Some(filename.clone()),
                    status: Some("downloading".to_string()),
                    overall_percent: match effective_total {
                        Some(total) if total > 0 => Some(
                            ((completed_bytes.saturating_add(progress.downloaded)) as f64
                                / total as f64
                                * 95.0)
                                .min(95.0),
                        ),
                        _ => None,
                    },
                    phase: Some(if format.has_video() {
                        "Downloading video".to_string()
                    } else {
                        "Downloading audio".to_string()
                    }),
                };
            }
            if is_cancelled(cancelled) {
                running.handle.cancel();
                match running.try_wait() {
                    Some(_) => break Err(AccelFail::Cancelled),
                    None => {
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                }
            }
            if take_pause(inner) {
                running.handle.cancel();
                // Drain the outcome so the engine thread finishes.
                loop {
                    if running.try_wait().is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                lock_arc(inner).set_stage(Stage::Paused);
                if !wait_while_paused(inner, cancelled) {
                    return Err(AccelFail::Cancelled);
                }
                let resume_stage = if format.has_video() {
                    Stage::DownloadingVideo
                } else {
                    Stage::DownloadingAudio
                };
                lock_arc(inner).set_stage(resume_stage);
                break Err(AccelFail::Paused);
            }
            match running.try_wait() {
                Some(Ok(outcome)) => {
                    if !outcome.ranged {
                        break Err(AccelFail::Failed(
                            "server refused ranges (single-stream only)".to_string(),
                        ));
                    }
                    break Ok(());
                }
                Some(Err(e)) => break Err(AccelFail::Failed(e.to_string())),
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        match outcome {
            Ok(()) => return Ok(final_temp),
            Err(AccelFail::Paused) => continue, // resume: engine picks up the sidecar
            Err(other) => return Err(other),
        }
    }
}

/// Runs the Delegate fallback job, mirroring its snapshot into ours
/// and honoring pause/resume/cancel flags.
fn fallback(inner: Arc<Mutex<AccInner>>, cancelled: &AtomicBool, params: &AcceleratedParams) {
    let (id, spec) = {
        let mut g = lock_arc(&inner);
        g.fell_back = true;
        g.set_stage(Stage::Extracting);
        (g.id.clone(), g.spec.clone())
    };
    let mut job = DelegateJob::new(id, spec);
    if let Err(e) = job.start(&params.binary, false) {
        let kind = e.kind().unwrap_or(ErrorKind::NoBinary);
        lock_arc(&inner).fail(kind, &e.to_string());
        return;
    }
    loop {
        if is_cancelled(cancelled) {
            job.cancel();
            lock_arc(&inner).set_stage(Stage::Cancelled);
            return;
        }
        if take_pause(&inner) {
            job.pause();
        }
        {
            let mut g = lock_arc(&inner);
            if g.resume_requested {
                g.resume_requested = false;
                let _ = job.resume(&params.binary);
            }
        }
        job.poll();
        let snap = job.snapshot();
        {
            let mut g = lock_arc(&inner);
            if g.fell_back {
                g.fell_back = false;
                let last = g.log.back().cloned().unwrap_or_default();
                g.log_line(format!("Accelerated: {}", crate::error::redact(&last)));
                g.log_line("Accelerated path failed; Delegate job started".to_string());
            }
            g.progress = snap.progress.clone();
            g.final_path = snap.final_path.clone();
            // Mirror every delegate stage: keeping the pre-fallback
            // stage left the card on "Checking link" (Extracting)
            // for the whole download.
            g.stage = match snap.state.as_str() {
                "done" => Stage::Done,
                "failed" => Stage::Failed,
                "paused" => Stage::Paused,
                "cancelled" => Stage::Cancelled,
                "downloading_video" => Stage::DownloadingVideo,
                "downloading_audio" => Stage::DownloadingAudio,
                "merging" => Stage::Merging,
                "post_processing" => Stage::PostProcessing,
                "queued" => Stage::Queued,
                _ => Stage::Extracting,
            };
            if snap.state == "done" || snap.state == "failed" || snap.state == "cancelled" {
                let prior: Vec<String> = g.log.iter().cloned().collect();
                g.log.clear();
                g.log.extend(prior);
                g.log.extend(snap.log_tail.iter().cloned());
                if let Some(kind_code) = &snap.error_kind {
                    if let Some(kind) = ErrorKind::from_code(kind_code) {
                        g.error = Some(kind);
                    }
                }
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn merge_with_ffmpeg(
    ffmpeg: &Path,
    inputs: &[PathBuf],
    output: &Path,
    inner: &Arc<Mutex<AccInner>>,
    cancelled: &AtomicBool,
) -> Result<(), AccelFail> {
    if let Some(parent) = output.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(output);
    let mut cmd = Command::new(ffmpeg);
    cmd.arg("-nostdin")
        .arg("-protocol_whitelist")
        .arg("file,crypto")
        .arg("-y");
    for input in inputs {
        cmd.arg("-i").arg(input);
    }
    cmd.args(["-c", "copy"]).arg(output);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| AccelFail::Failed(format!("ffmpeg failed to start: {e}")))?;
    // Drain stderr with a cap so a chatty/hostile input cannot OOM us.
    let mut stderr_pipe = child.stderr.take();
    let mut stderr_thread = std::thread::Builder::new()
        .spawn(move || match stderr_pipe.as_mut() {
            Some(pipe) => crate::probe::read_capped(pipe, 64 * 1024, true).0,
            None => Vec::new(),
        })
        .ok();
    let deadline = std::time::Instant::now() + Duration::from_secs(30 * 60);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if is_cancelled(cancelled) {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(t) = stderr_thread.take() {
                        let _ = t.join();
                    }
                    return Err(AccelFail::Cancelled);
                }
                if take_pause(inner) {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(t) = stderr_thread.take() {
                        let _ = t.join();
                    }
                    return Err(AccelFail::Paused);
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(t) = stderr_thread.take() {
                        let _ = t.join();
                    }
                    return Err(AccelFail::Failed("ffmpeg merge timed out".into()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                if let Some(t) = stderr_thread.take() {
                    let _ = t.join();
                }
                return Err(AccelFail::Failed(format!("ffmpeg wait failed: {e}")));
            }
        }
    };
    let stderr = stderr_thread
        .take()
        .and_then(|t| t.join().ok())
        .unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&stderr);
        let first = stderr.lines().next().unwrap_or("ffmpeg failed");
        Err(AccelFail::Failed(format!("ffmpeg merge failed: {first}")))
    }
}

/// True when the format URL's host is the page host or a subdomain
/// of it, so the page cookie may be attached (C3).
fn cookie_host_allowed(page_url: &str, format_url: &str) -> bool {
    let (Some(page), Some(format)) = (url_host(page_url), url_host(format_url)) else {
        return false;
    };
    format == page || format.ends_with(&format!(".{page}"))
}

fn final_ext(spec: &JobSpec, formats: &[Format]) -> String {
    if let Some(m) = &spec.merge_output_format {
        if let Some(ext) = crate::probe::sanitize_media_ext(Some(m)) {
            return ext;
        }
    }
    // Extractor-controlled ext is sanitized to a plain token:
    // `mp4.exe` must never become the saved filename's extension.
    formats
        .iter()
        .find(|f| f.has_video())
        .and_then(|f| crate::probe::sanitize_media_ext(f.ext.as_deref()))
        .unwrap_or_else(|| "mkv".to_string())
}

/// Renders the yt-dlp-style output template for the keys we know;
/// unknown `%(key)s` patterns are dropped.
fn render_template(template: &str, title: Option<&str>, id: Option<&str>, ext: &str) -> String {
    let title = sanitize_component(title.unwrap_or("media"));
    let id = sanitize_component(id.unwrap_or("media"));
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("%(") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find(')') {
            // Keys may carry a format spec: `%(upload_date>%Y)s`.
            let key = after[..end].split('>').next().unwrap_or("");
            let value = match key {
                "title" => title.as_str(),
                "id" => id.as_str(),
                "ext" => ext,
                _ => "",
            };
            out.push_str(value);
            rest = &after[end + 1..];
            // Drop a conversion spec (`05d`, `s`, `j`, …) (C16).
            let spec_len = rest
                .find(|c: char| c.is_ascii_alphabetic())
                .filter(|&i| rest[..i].bytes().all(|b| b.is_ascii_digit() || b == b'.'))
                .map(|i| i + 1)
                .unwrap_or(0);
            rest = &rest[spec_len..];
        } else {
            break;
        }
    }
    out.push_str(rest);
    let cleaned = sanitize_component(&out);
    if cleaned.is_empty() {
        format!("{title} [{id}].{ext}")
    } else {
        cleaned
    }
}

/// Unicode bidi controls that spoof filename display order
/// (e.g. `video\u{202e}exe.mp4` rendering as an .mp4).
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{feff}')
}

/// Path-safe component: separators and control chars become `_`,
/// trimmed and capped. Never empty when the input is non-empty.
fn sanitize_component(s: &str) -> String {
    let mut out: String = s
        .chars()
        .filter(|c| !is_bidi_control(*c))
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    while out.len() > 160 {
        out.pop();
    }
    let trimmed = out.trim_matches(|c| c == ' ' || c == '.').to_string();
    if trimmed.is_empty() {
        return "_".to_string();
    }
    // Windows reserved device names (CON, NUL, COM1, …) (C13).
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
        || matches!(
            device,
            Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        )
    {
        format!("_{trimmed}")
    } else {
        trimmed
    }
}

/// Plain progressive HTTP(S) format check for Accelerated routing:
/// direct URL present, protocol not HLS/DASH (those stay Delegate).
pub fn is_plain_https_format(format: &Format) -> bool {
    let Some(url) = &format.url else {
        return false;
    };
    // Real URL validation (C3): http/https, host present, no
    // credentials, no non-public IP-literal/localhost host.
    if validate_media_url(url).is_err() {
        return false;
    }
    if let Some(host) = url_host(url) {
        if validate_public_host(&host).is_err() {
            return false;
        }
    } else {
        return false;
    }
    match format.protocol.as_deref() {
        Some(p) => {
            let p = p.to_ascii_lowercase();
            !(p.contains("m3u8") || p.contains("dash") || p.contains("rtmp"))
        }
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delegate::JobSpec;

    fn format(url: &str) -> Format {
        Format {
            url: Some(url.into()),
            ext: Some("mp4".into()),
            vcodec: Some("avc1".into()),
            acodec: Some("mp4a".into()),
            ..Format::default()
        }
    }

    #[test]
    fn plain_format_validation() {
        assert!(is_plain_https_format(&format(
            "https://cdn.example.com/v.mp4"
        )));
        assert!(!is_plain_https_format(&format("https://127.0.0.1/v.mp4")));
        assert!(!is_plain_https_format(&format("file:///etc/passwd")));
        assert!(!is_plain_https_format(&format(
            "https://user:pass@cdn.example.com/v"
        )));
        let mut hls = format("https://cdn.example.com/v.m3u8");
        hls.protocol = Some("m3u8_native".into());
        assert!(!is_plain_https_format(&hls));
    }

    #[test]
    fn cookie_scoped_to_page_host() {
        assert!(cookie_host_allowed(
            "https://www.youtube.com/watch?v=1",
            "https://www.youtube.com/videoplayback"
        ));
        assert!(cookie_host_allowed(
            "https://example.com/v",
            "https://cdn.example.com/v.mp4"
        ));
        assert!(!cookie_host_allowed(
            "https://example.com/v",
            "https://evil.example.net/v.mp4"
        ));
        assert!(!cookie_host_allowed(
            "https://example.com/v",
            "https://example.com.evil.net/v.mp4"
        ));
    }

    #[test]
    fn empty_formats_fail_cleanly_not_panic() {
        let dir = std::env::temp_dir().join(format!("getrix-accel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let spec = JobSpec::new("https://example.com/v", "b", dir.clone());
        let job = AcceleratedJob::start(
            "media-test".into(),
            spec,
            Vec::new(),
            AcceleratedParams {
                binary: PathBuf::from("/nonexistent/yt-dlp"),
                ffmpeg: None,
                title: None,
                media_id: None,
            },
        );
        for _ in 0..100 {
            if !job.is_running() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!job.is_running());
        assert_eq!(job.snapshot().state, "failed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uniquified_path_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("getrix-uniq-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("movie.mp4"), b"old").unwrap();
        let path = uniquified_path(&dir, "movie.mp4").unwrap();
        assert_eq!(path.file_name().unwrap(), "movie (1).mp4");
        assert_eq!(std::fs::read(dir.join("movie.mp4")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn template_format_specs_and_reserved_names() {
        assert_eq!(
            render_template("%(title)05d.%(ext)s", Some("Song"), Some("x"), "mp3"),
            "Song.mp3"
        );
        assert_eq!(sanitize_component("CON"), "_CON");
        assert_eq!(sanitize_component("nul.txt"), "_nul.txt");
    }
}
