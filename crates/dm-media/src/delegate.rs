//! Delegate mode execution (docs/06 section 6): yt-dlp downloads and
//! merges; we parse `--newline` + JSON `--progress-template` output.
//! Pause terminates the process tree gracefully (then kills); resume
//! restarts with `--continue` and the same output template; cancel
//! kills the whole tree. Max 2 simultaneous media jobs.
//!
//! Windows note: process-tree kill uses `taskkill /T` (see proc.rs);
//! yt-dlp's ffmpeg grandchild coverage there is best-effort — Job
//! Objects are the documented follow-up.

use crate::components::ComponentManager;
use crate::error::{classify, redact, ErrorKind, MediaError};
use crate::model::MediaInfo;
use crate::model::{parse_progress_line, Progress};
use crate::probe::{
    run_probe, validate_cookies, validate_media_url, validate_proxy, CookiesMode, ProbeOptions,
};
use crate::proc::{scrubbed_command, signal_tree};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Max simultaneous Delegate jobs (docs/06 section 6).
pub const MAX_PARALLEL_JOBS: usize = 2;

/// Lines of yt-dlp output kept per job (docs/06 section 8).
pub const LOG_TAIL_LINES: usize = 200;

/// Probe-cache entry cap (C2): oldest entries are evicted beyond this.
pub const MAX_PROBE_CACHE_ENTRIES: usize = 128;
/// Terminal jobs retained for snapshot history (C8).
const MAX_TERMINAL_JOBS: usize = 32;
/// Per-line cap for child output (C6); longer lines are truncated.
const MAX_OUTPUT_LINE: usize = 64 * 1024;
/// Bounded reader channel (C6): progress lines are dropped, never
/// queued without limit, when the manager is not polling.
const OUTPUT_CHANNEL_CAP: usize = 4096;

/// Poison-tolerant lock: a panic while holding a job/manager mutex
/// must not wedge every later operation (C4).
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Poison-tolerant lock through an `Arc<Mutex<T>>`.
pub(crate) fn lock_arc<T>(mutex: &Arc<Mutex<T>>) -> std::sync::MutexGuard<'_, T> {
    lock(mutex.as_ref())
}

/// JSON progress template. The `download:` prefix lets the parser
/// distinguish progress from banners; bare `NA` values are rewritten
/// to `:null` by `parse_progress_line` (Spike D finding).
pub const DOWNLOAD_TEMPLATE: &str = "download:{\"downloaded_bytes\":%(progress.downloaded_bytes)s,\"total_bytes\":%(progress.total_bytes)s,\"speed\":%(progress.speed)s,\"eta_seconds\":%(progress.eta)s,\"fragment_index\":%(progress.fragment_index)s,\"fragment_count\":%(progress.fragment_count)s,\"status\":\"%(progress.status)s\"}";

/// Default output template (docs/06 section 6).
pub const DEFAULT_OUTPUT_TEMPLATE: &str = "%(title)s [%(id)s].%(ext)s";

/// Everything needed to run one Delegate job. Argument arrays only —
/// never shell strings (AGENTS.md golden rule 6).
#[derive(Debug, Clone)]
pub struct JobSpec {
    /// Page/media URL.
    pub url: String,
    /// yt-dlp format selector (`bv*+ba/b`, preset-expanded, …).
    pub format_selector: String,
    /// Destination directory.
    pub output_dir: PathBuf,
    /// Output template (relative to `output_dir`).
    pub output_template: String,
    /// Audio extraction format (`mp3`/`m4a`/`opus`) for audio presets.
    pub audio_format: Option<String>,
    /// Merge into this container (`mp4`/`mkv`/`webm`), when chosen.
    pub merge_output_format: Option<String>,
    /// Embed the thumbnail into the output file.
    pub embed_thumbnail: bool,
    /// Split output by chapters into separate files.
    pub split_chapters: bool,
    /// Download subtitles (manual and automatic captions).
    pub write_subtitles: bool,
    /// Subtitle languages to fetch; empty means yt-dlp's default (all).
    pub subtitle_langs: Vec<String>,
    /// Authentication mode.
    pub cookies: CookiesMode,
    /// Proxy URL, when configured.
    pub proxy: Option<String>,
    /// Managed Deno path (`--js-runtimes deno:<path>`).
    pub js_runtime: Option<PathBuf>,
    /// Managed ffmpeg location (`--ffmpeg-location`).
    pub ffmpeg_location: Option<PathBuf>,
    /// Concurrent fragments (default 4, docs/06 section 6).
    pub concurrent_fragments: u32,
    /// Extra child environment (tests use it for fake-binary modes).
    pub env_extra: Vec<(String, String)>,
}

impl JobSpec {
    /// Spec with documented defaults.
    pub fn new(
        url: impl Into<String>,
        format_selector: impl Into<String>,
        output_dir: PathBuf,
    ) -> Self {
        JobSpec {
            url: url.into(),
            format_selector: format_selector.into(),
            output_dir,
            output_template: DEFAULT_OUTPUT_TEMPLATE.into(),
            audio_format: None,
            merge_output_format: None,
            embed_thumbnail: false,
            split_chapters: false,
            write_subtitles: false,
            subtitle_langs: Vec::new(),
            cookies: CookiesMode::None,
            proxy: None,
            js_runtime: None,
            ffmpeg_location: None,
            concurrent_fragments: 4,
            env_extra: Vec::new(),
        }
    }

    /// Validate every caller-influenced field before spawn (C1/C12/C13).
    pub fn validate(&self) -> Result<(), MediaError> {
        validate_media_url(&self.url)?;
        validate_cookies(&self.cookies)?;
        if let Some(proxy) = &self.proxy {
            validate_proxy(proxy)?;
        }
        validate_output_template(&self.output_template)?;
        if self.format_selector.is_empty()
            || self.format_selector.len() > 512
            || self.format_selector.chars().any(|c| c.is_control())
            || self.format_selector.starts_with('-')
        {
            return Err(MediaError::InvalidSpec("invalid format selector".into()));
        }
        if let Some(fmt) = &self.audio_format {
            if !matches!(
                fmt.as_str(),
                "best" | "aac" | "alac" | "flac" | "m4a" | "mp3" | "opus" | "vorbis" | "wav"
            ) {
                return Err(MediaError::InvalidSpec(format!(
                    "unsupported audio format: {fmt}"
                )));
            }
        }
        if let Some(fmt) = &self.merge_output_format {
            if !matches!(
                fmt.as_str(),
                "mkv" | "mp4" | "ogg" | "webm" | "mov" | "flv" | "avi"
            ) {
                return Err(MediaError::InvalidSpec(format!(
                    "unsupported merge output format: {fmt}"
                )));
            }
        }
        if self.subtitle_langs.len() > 32
            || self.subtitle_langs.iter().any(|lang| {
                lang.is_empty()
                    || lang.len() > 64
                    || lang.starts_with('-')
                    || !lang.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'*' | b'+')
                    })
            })
        {
            return Err(MediaError::InvalidSpec("invalid subtitle languages".into()));
        }
        if !(1..=16).contains(&self.concurrent_fragments) {
            return Err(MediaError::InvalidSpec(
                "concurrent fragments must be 1..=16".into(),
            ));
        }
        Ok(())
    }

    /// Full yt-dlp argument array. `resume` adds `--continue` with the
    /// same output template (docs/06 section 6). Callers should run
    /// [`JobSpec::validate`] first; `args` still confines the output
    /// template and places `--` before the URL as defence in depth.
    pub fn args(&self, resume: bool) -> Vec<String> {
        let template = if validate_output_template(&self.output_template).is_ok() {
            self.output_template.as_str()
        } else {
            DEFAULT_OUTPUT_TEMPLATE
        };
        let full_template = self.output_dir.join(template).display().to_string();
        let mut args: Vec<String> = vec![
            "--ignore-config".into(),
            "--newline".into(),
            "--no-playlist".into(),
            "-f".into(),
            self.format_selector.clone(),
            "-o".into(),
            full_template,
            "--progress-template".into(),
            DOWNLOAD_TEMPLATE.into(),
            "--print".into(),
            "after_move:filepath".into(),
            "--concurrent-fragments".into(),
            self.concurrent_fragments.clamp(1, 16).to_string(),
        ];
        if let Some(fmt) = &self.audio_format {
            args.push("-x".into());
            args.push("--audio-format".into());
            args.push(fmt.clone());
        }
        if let Some(fmt) = &self.merge_output_format {
            args.push("--merge-output-format".into());
            args.push(fmt.clone());
        }
        if self.embed_thumbnail {
            args.push("--embed-thumbnail".into());
        }
        if self.split_chapters {
            args.push("--split-chapters".into());
        }
        if self.write_subtitles {
            args.push("--write-subs".into());
            args.push("--write-auto-subs".into());
            if !self.subtitle_langs.is_empty() {
                args.push("--sub-langs".into());
                args.push(self.subtitle_langs.join(","));
            }
        }
        if resume {
            args.push("--continue".into());
        }
        args.extend(self.cookies.args());
        if let Some(proxy) = &self.proxy {
            args.push("--proxy".into());
            args.push(proxy.clone());
        }
        if let Some(runtime) = &self.js_runtime {
            args.push("--js-runtimes".into());
            args.push(format!("deno:{}", runtime.display()));
            if crate::probe::url_host(&self.url)
                .is_some_and(|h| crate::probe::is_youtube_host(&h))
            {
                // EJS challenge solver + client list: yt-dlp skips
                // bot-walled clients and merges formats from the rest,
                // so a download that probed OK does not die on the
                // default client alone.
                args.push("--remote-components".into());
                args.push("ejs:github".into());
                args.push("--extractor-args".into());
                args.push("youtube:player_client=default,tv,web_safari".into());
            }
        }
        if let Some(ffmpeg) = &self.ffmpeg_location {
            args.push("--ffmpeg-location".into());
            args.push(ffmpeg.display().to_string());
        }
        args.push("--".into());
        args.push(self.url.clone());
        args
    }
}

/// Output template must stay inside `output_dir` (C13): relative, no
/// `..`/root/prefix components, no control characters, and no
/// Windows reserved device names in any component.
pub fn validate_output_template(template: &str) -> Result<(), MediaError> {
    let invalid = || MediaError::InvalidSpec("invalid output template".into());
    if template.is_empty()
        || template.len() > 512
        || template.chars().any(|c| c.is_control())
        || template.contains('\\')
    {
        return Err(invalid());
    }
    let path = Path::new(template);
    if path.is_absolute() {
        return Err(invalid());
    }
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => {
                let part = part.to_str().ok_or_else(invalid)?;
                // Drive/ADS colon and reserved device stems (CON, NUL,
                // COM1, …), including `CON.%(ext)s` shapes.
                if part.contains(':') {
                    return Err(invalid());
                }
                let stem = part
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
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
    }
    Ok(())
}

/// Job stage, derived from yt-dlp output lines (docs/06 section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Created, not yet spawned.
    Queued,
    /// yt-dlp is extracting page info.
    Extracting,
    /// Downloading the video stream.
    DownloadingVideo,
    /// Downloading the audio stream.
    DownloadingAudio,
    /// Merging audio+video (ffmpeg).
    Merging,
    /// Post-processing (extract audio, embed, move).
    PostProcessing,
    /// Finished successfully.
    Done,
    /// Failed; `error_kind` carries the guided-fix taxonomy.
    Failed,
    /// Paused by the user (process tree terminated gracefully).
    Paused,
    /// Cancelled by the user (process tree killed).
    Cancelled,
}

impl Stage {
    /// Wire name for the snapshot `state` field.
    pub fn as_str(&self) -> &'static str {
        match self {
            Stage::Queued => "queued",
            Stage::Extracting => "extracting",
            Stage::DownloadingVideo => "downloading_video",
            Stage::DownloadingAudio => "downloading_audio",
            Stage::Merging => "merging",
            Stage::PostProcessing => "post_processing",
            Stage::Done => "done",
            Stage::Failed => "failed",
            Stage::Paused => "paused",
            Stage::Cancelled => "cancelled",
        }
    }

    /// True when no process should be alive for this job.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Stage::Done | Stage::Failed | Stage::Cancelled)
    }
}

/// Point-in-time job view for the API/UI (10 Hz snapshots, docs/06 §6).
#[derive(Debug, Clone, Serialize)]
pub struct JobSnapshot {
    /// Execution path: "delegate" or "accelerated".
    pub mode: String,
    /// Job id.
    pub id: String,
    /// Source URL.
    pub url: String,
    /// Stage wire name.
    pub state: String,
    /// Latest parsed progress.
    pub progress: Progress,
    /// Final output path (from `after_move:filepath`), when known.
    pub final_path: Option<PathBuf>,
    /// Guided-fix error kind code, when failed.
    pub error_kind: Option<String>,
    /// Guided-fix message, when failed.
    pub error_message: Option<String>,
    /// Primary guided action, when failed.
    pub error_action: Option<String>,
    /// Last ≤200 yt-dlp output lines, secrets redacted.
    pub log_tail: Vec<String>,
    /// Format selector in use.
    pub format_selector: String,
    /// Cookies mode description (never the secret itself).
    pub cookies_mode: String,
    /// Destination directory.
    pub output_dir: PathBuf,
}

/// One running/paused Delegate job.
pub struct DelegateJob {
    id: String,
    spec: JobSpec,
    stage: Stage,
    progress: Progress,
    log: VecDeque<String>,
    child: Option<Child>,
    out_rx: Option<mpsc::Receiver<String>>,
    err_rx: Option<mpsc::Receiver<String>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    final_path: Option<PathBuf>,
    error: Option<(ErrorKind, String)>,
}

impl DelegateJob {
    /// New job in `queued` state (not spawned yet).
    pub fn new(id: String, spec: JobSpec) -> Self {
        DelegateJob {
            id,
            spec,
            stage: Stage::Queued,
            progress: Progress::default(),
            log: VecDeque::new(),
            child: None,
            out_rx: None,
            err_rx: None,
            readers: Vec::new(),
            final_path: None,
            error: None,
        }
    }

    /// Job id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Current stage.
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// True while a child process is alive.
    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    /// Spawn yt-dlp. `resume=true` passes `--continue`.
    pub fn start(&mut self, binary: &Path, resume: bool) -> Result<(), MediaError> {
        if self.child.is_some() {
            return Ok(());
        }
        if self.stage.is_terminal() {
            return Err(MediaError::InvalidSpec(
                "a finished/cancelled job cannot be restarted".into(),
            ));
        }
        self.spec.validate()?;
        let args = self.spec.args(resume);
        let mut child = scrubbed_command(binary, &self.spec.env_extra)
            .args(&args)
            .spawn()
            .map_err(|e| MediaError::Spawn(e.to_string()))?;
        let (out_tx, out_rx) = mpsc::sync_channel::<String>(OUTPUT_CHANNEL_CAP);
        let (err_tx, err_rx) = mpsc::sync_channel::<String>(OUTPUT_CHANNEL_CAP);
        let mut readers_ok = true;
        if let Some(stdout) = child.stdout.take() {
            match spawn_reader(stdout, out_tx) {
                Some(handle) => self.readers.push(handle),
                None => readers_ok = false,
            }
        }
        if let Some(stderr) = child.stderr.take() {
            match spawn_reader(stderr, err_tx) {
                Some(handle) => self.readers.push(handle),
                None => readers_ok = false,
            }
        }
        if !readers_ok {
            // Without a drain thread the child would block on a full
            // pipe and hang the job: stop it and fail plainly.
            let _ = child.kill();
            let _ = child.wait();
            self.join_readers();
            return Err(MediaError::Spawn(
                "could not start output reader thread".into(),
            ));
        }
        self.child = Some(child);
        self.out_rx = Some(out_rx);
        self.err_rx = Some(err_rx);
        self.stage = Stage::Extracting;
        self.error = None;
        Ok(())
    }

    /// Drain available output and reap the child if it exited.
    /// Call frequently (manager snapshots do this at 10 Hz).
    pub fn poll(&mut self) {
        self.drain();
        self.reap();
    }

    fn drain(&mut self) {
        self.drain_channel(true);
        self.drain_channel(false);
    }

    fn drain_channel(&mut self, stdout: bool) {
        let rx = if stdout { &self.out_rx } else { &self.err_rx };
        let Some(rx) = rx else { return };
        let mut lines = Vec::new();
        while let Ok(line) = rx.try_recv() {
            lines.push(line);
            if lines.len() >= 1000 {
                break;
            }
        }
        for line in lines {
            self.note_line(stdout, &line);
        }
    }

    fn reap(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                self.finish(status);
            }
            Ok(None) => {
                self.child = Some(child);
            }
            Err(_) => {
                self.child = None;
            }
        }
    }

    fn finish(&mut self, status: std::process::ExitStatus) {
        self.drain();
        self.join_readers();
        // Final lines can arrive between the first drain and the
        // readers reaching EOF; classify only after draining them (C5).
        self.drain();
        if status.success() {
            self.stage = Stage::Done;
        } else {
            let tail: Vec<String> = self.log.iter().cloned().collect();
            let kind = classify(&tail.join("\n"));
            self.error = Some((kind, status.to_string()));
            self.stage = Stage::Failed;
        }
    }

    fn join_readers(&mut self) {
        // A grandchild that inherited a pipe (and left the process
        // group) could keep a reader blocked forever; bound the join
        // and detach rather than hang pause/cancel/finish (C6).
        let readers: Vec<_> = std::mem::take(&mut self.readers);
        if readers.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel::<()>();
        let _ = std::thread::Builder::new().spawn(move || {
            for handle in readers {
                let _ = handle.join();
            }
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }

    fn note_line(&mut self, stdout: bool, line: &str) {
        let clean = redact(line);
        self.log.push_back(clean);
        while self.log.len() > LOG_TAIL_LINES {
            self.log.pop_front();
        }
        if !stdout {
            return;
        }
        if let Some(progress) = parse_progress_line(line) {
            self.progress = progress;
            if matches!(self.stage, Stage::Queued | Stage::Extracting) {
                self.stage = if is_audio_filename(self.progress.filename.as_deref()) {
                    Stage::DownloadingAudio
                } else {
                    Stage::DownloadingVideo
                };
            }
            return;
        }
        if line.contains("[Merger]") {
            self.stage = Stage::Merging;
        } else if line.contains("[ExtractAudio]") || line.contains("Post-processing") {
            self.stage = Stage::PostProcessing;
        } else if let Some(dest) = destination_candidate(line) {
            // `[download] Destination: <path>` — the progress template
            // carries no filename, so this drives the audio/video
            // stage label, including the second (audio) file (C5).
            self.progress.filename = Some(dest.clone());
            if !self.stage.is_terminal() && self.stage != Stage::Paused {
                self.stage = if is_audio_filename(Some(&dest)) {
                    Stage::DownloadingAudio
                } else {
                    Stage::DownloadingVideo
                };
            }
        } else if let Some(path) = final_path_candidate(line, &self.spec.output_dir) {
            // `after_move:filepath` prints the finished file's path.
            self.final_path = Some(path);
        }
    }

    /// Pause: SIGINT the process group, 2 s grace, then SIGKILL
    /// (docs/06 section 6). The job stays resumable via `--continue`.
    pub fn pause(&mut self) {
        self.poll();
        if self.child.is_none() || self.stage.is_terminal() {
            return;
        }
        if let Some(child) = &self.child {
            signal_tree(child, false);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            self.drain();
            let exited = matches!(self.child.as_mut().map(|c| c.try_wait()), Some(Ok(Some(_))));
            if exited || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if let Some(mut child) = self.child.take() {
            let still_running = matches!(child.try_wait(), Ok(None));
            if still_running {
                signal_tree(&child, true);
            }
            // Bounded wait (C7): never hang the API thread on a child
            // that ignores termination; dropping the handle detaches.
            let _ = crate::probe::wait_with_deadline(
                &mut child,
                Instant::now() + Duration::from_secs(5),
            );
        }
        self.join_readers();
        self.drain();
        if self.stage != Stage::Done {
            self.stage = Stage::Paused;
        }
    }

    /// Resume a paused job with `--continue` (same output template).
    pub fn resume(&mut self, binary: &Path) -> Result<(), MediaError> {
        if self.child.is_some() {
            return Ok(());
        }
        if self.stage != Stage::Paused {
            return Err(MediaError::InvalidSpec(
                "only a paused job can be resumed".into(),
            ));
        }
        self.start(binary, true)
    }

    /// Cancel: kill the whole process tree (docs/06 section 6).
    /// Partial-file deletion is a UI decision and not done here.
    pub fn cancel(&mut self) {
        self.poll();
        if self.stage.is_terminal() {
            return;
        }
        if let Some(mut child) = self.child.take() {
            signal_tree(&child, true);
            let _ = crate::probe::wait_with_deadline(
                &mut child,
                Instant::now() + Duration::from_secs(5),
            );
        }
        self.join_readers();
        self.drain();
        self.stage = Stage::Cancelled;
    }

    /// Current snapshot (call `poll` first for freshness).
    pub fn snapshot(&self) -> JobSnapshot {
        let (error_kind, error_message, error_action) = match &self.error {
            Some((kind, _status)) => (
                Some(kind.code().to_string()),
                Some(kind.message().to_string()),
                Some(kind.action().to_string()),
            ),
            None => (None, None, None),
        };
        JobSnapshot {
            mode: "delegate".to_string(),
            id: self.id.clone(),
            url: self.spec.url.clone(),
            state: self.stage.as_str().to_string(),
            progress: self.progress.clone(),
            final_path: self.final_path.clone(),
            error_kind,
            error_message,
            error_action,
            log_tail: self.log.iter().cloned().collect(),
            format_selector: self.spec.format_selector.clone(),
            cookies_mode: self.spec.cookies.describe(),
            output_dir: self.spec.output_dir.clone(),
        }
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    tx: mpsc::SyncSender<String>,
) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .spawn(move || {
            // Byte-wise reading with a per-line cap and lossy UTF-8 (C6):
            // one invalid-UTF-8 or gigantic line must not kill the reader
            // (which would fill the pipe and wedge yt-dlp) or memory.
            let mut line: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 8192];
            let mut truncated = false;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        for &byte in &chunk[..n] {
                            if byte == b'\n' {
                                let text = String::from_utf8_lossy(&line).into_owned();
                                line.clear();
                                truncated = false;
                                // Drop on a full channel instead of
                                // queueing without bound (C6).
                                if tx.try_send(text).is_err() {
                                    // Full or disconnected: keep draining
                                    // the pipe so the child never blocks.
                                }
                            } else if line.len() < MAX_OUTPUT_LINE {
                                line.push(byte);
                            } else if !truncated {
                                truncated = true;
                                line.extend_from_slice(b"\xe2\x80\xa6[truncated]");
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            if !line.is_empty() {
                let _ = tx.try_send(String::from_utf8_lossy(&line).into_owned());
            }
        })
        .ok()
}

/// `[download] Destination: <path>` target, when present.
fn destination_candidate(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("[download] Destination:")?;
    let dest = rest.trim();
    if dest.is_empty() {
        None
    } else {
        Some(dest.to_string())
    }
}

fn is_audio_filename(name: Option<&str>) -> bool {
    let Some(name) = name else { return false };
    let lower = name.to_lowercase();
    [
        ".m4a", ".opus", ".mp3", ".aac", ".flac", ".ogg", ".wav", ".webm",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext) && !lower.ends_with(".m4a.mp4"))
        && !lower.ends_with(".mp4")
        && !lower.ends_with(".mkv")
}

/// A stdout line that is just a finished file's path (from
/// `--print after_move:filepath`): no bracket banners, no spaces in
/// the middle of a sentence, ends with a media-ish extension.
fn final_path_candidate(line: &str, output_dir: &Path) -> Option<PathBuf> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('[') || trimmed.starts_with('{') {
        return None;
    }
    let lower = trimmed.to_lowercase();
    const EXTS: &[&str] = &[
        ".mp4", ".mkv", ".webm", ".m4a", ".mp3", ".opus", ".aac", ".flac", ".ogg", ".wav", ".mov",
        ".avi", ".m4v", ".ts", ".m4b", ".flv", ".3gp",
    ];
    if !EXTS.iter().any(|ext| lower.ends_with(ext)) {
        return None;
    }
    // Only accept a path that exists under the job's output directory
    // (C16): a banner/title line ending in a media extension, or a
    // path elsewhere on disk, must not become `final_path`.
    let candidate = if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        output_dir.join(trimmed)
    };
    let canonical = candidate.canonicalize().ok()?;
    let root = output_dir.canonicalize().ok()?;
    if canonical.starts_with(&root) && canonical.is_file() {
        Some(canonical)
    } else {
        None
    }
}

/// Probe cache + Delegate job registry (docs/06 sections 4 and 6).
/// Lives in dm-api behind a static for command dispatch; tests build
/// their own instances.
pub struct MediaManager {
    /// Component manager (managed yt-dlp/deno/ffmpeg binaries).
    pub components: ComponentManager,
    cache: Mutex<HashMap<String, (Instant, MediaInfo)>>,
    jobs: Mutex<HashMap<String, Arc<Mutex<DelegateJob>>>>,
    accelerated: Mutex<HashMap<String, crate::accelerated::AcceleratedJob>>,
    counter: AtomicU64,
    /// Serializes cap-check + spawn + insert so concurrent starts and
    /// resumes cannot exceed MAX_PARALLEL_JOBS (C8).
    start_lock: Mutex<()>,
}

/// Probe cache TTL (docs/06 section 4).
pub const PROBE_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

impl MediaManager {
    /// Manager with components rooted at `components_root`
    /// (`<data_dir>/components`).
    pub fn new(components_root: PathBuf) -> Self {
        MediaManager {
            components: ComponentManager::new(components_root),
            cache: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            accelerated: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
            start_lock: Mutex::new(()),
        }
    }

    /// Probe a URL with the given yt-dlp binary (30 s default timeout
    /// inside `opts`). Results are cached for 10 minutes.
    pub fn probe(
        &self,
        binary: &Path,
        url: &str,
        opts: &ProbeOptions,
    ) -> Result<MediaInfo, MediaError> {
        validate_media_url(url)?;
        validate_cookies(&opts.cookies)?;
        if let Some(proxy) = &opts.proxy {
            validate_proxy(proxy)?;
        }
        let key = probe_cache_key(binary, url, opts);
        {
            let cache = lock(&self.cache);
            if let Some((at, info)) = cache.get(&key) {
                if at.elapsed() < PROBE_CACHE_TTL {
                    return Ok(info.clone());
                }
            }
        }
        let info = run_probe(binary, url, opts)?;
        let mut cache = lock(&self.cache);
        // Sweep expired, then evict oldest beyond the cap (C2).
        cache.retain(|_, (at, _)| at.elapsed() < PROBE_CACHE_TTL);
        while cache.len() >= MAX_PROBE_CACHE_ENTRIES {
            let oldest = cache
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    cache.remove(&k);
                }
                None => break,
            }
        }
        cache.insert(key, (Instant::now(), info.clone()));
        Ok(info)
    }

    /// Start a Delegate download. Returns the job id. Fails with
    /// `Busy` when 2 jobs are already running (docs/06 section 6).
    pub fn start_download(&self, binary: &Path, spec: JobSpec) -> Result<String, MediaError> {
        spec.validate()?;
        let _guard = lock(&self.start_lock);
        if self.active_count() >= MAX_PARALLEL_JOBS {
            return Err(MediaError::Busy);
        }
        self.prune_terminal();
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("media-{n}");
        let mut job = DelegateJob::new(id.clone(), spec);
        job.start(binary, false)?;
        lock(&self.jobs).insert(id.clone(), Arc::new(Mutex::new(job)));
        Ok(id)
    }

    /// Drop oldest terminal jobs beyond the retention cap (C8) so
    /// history/log memory and snapshot cost stay bounded.
    fn prune_terminal(&self) {
        fn job_number(id: &str) -> u64 {
            id.strip_prefix("media-")
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
        }
        {
            let mut jobs = lock(&self.jobs);
            let mut terminal: Vec<String> = jobs
                .iter()
                .filter(|(_, job)| lock_arc(job).stage().is_terminal())
                .map(|(id, _)| id.clone())
                .collect();
            terminal.sort_by_key(|id| job_number(id));
            while terminal.len() >= MAX_TERMINAL_JOBS {
                let oldest = terminal.remove(0);
                jobs.remove(&oldest);
            }
        }
        {
            let mut accel = lock(&self.accelerated);
            let mut terminal: Vec<String> = accel
                .iter()
                .filter(|(_, job)| !job.is_running())
                .map(|(id, _)| id.clone())
                .collect();
            terminal.sort_by_key(|id| job_number(id));
            while terminal.len() >= MAX_TERMINAL_JOBS {
                let oldest = terminal.remove(0);
                accel.remove(&oldest);
            }
        }
    }

    /// Number of jobs running (Delegate children + Accelerated
    /// workers; Delegate jobs are reaped first).
    pub fn active_count(&self) -> usize {
        let jobs: Vec<Arc<Mutex<DelegateJob>>> = lock(&self.jobs).values().cloned().collect();
        let mut active = 0;
        for job in &jobs {
            let mut job = lock_arc(job);
            job.poll();
            if job.is_running() {
                active += 1;
            }
        }
        let accel = lock(&self.accelerated);
        active + accel.values().filter(|j| j.is_running()).count()
    }

    fn job_arc(&self, id: &str) -> Result<Arc<Mutex<DelegateJob>>, MediaError> {
        lock(&self.jobs)
            .get(id)
            .cloned()
            .ok_or_else(|| MediaError::NotFound(id.to_string()))
    }

    /// Pause a job (graceful process-tree termination).
    pub fn pause(&self, id: &str) -> Result<JobSnapshot, MediaError> {
        {
            let accel = lock(&self.accelerated);
            if let Some(job) = accel.get(id) {
                job.pause();
                return Ok(job.snapshot());
            }
        }
        let job = self.job_arc(id)?;
        let mut job = lock_arc(&job);
        job.pause();
        Ok(job.snapshot())
    }

    /// Resume a paused job with `--continue`. Re-checks the parallel
    /// cap (C8): pausing must not let extra jobs start and then all
    /// resume past the limit.
    pub fn resume(&self, id: &str, binary: &Path) -> Result<JobSnapshot, MediaError> {
        let _guard = lock(&self.start_lock);
        // Determine paused-ness without holding locks across
        // active_count (which locks the same mutexes).
        let accel_paused = {
            let accel = lock(&self.accelerated);
            accel.get(id).map(|job| job.snapshot().state == "paused")
        };
        if let Some(paused) = accel_paused {
            if paused && self.active_count() >= MAX_PARALLEL_JOBS {
                return Err(MediaError::Busy);
            }
            let accel = lock(&self.accelerated);
            let job = accel
                .get(id)
                .ok_or_else(|| MediaError::NotFound(id.into()))?;
            job.resume();
            return Ok(job.snapshot());
        }
        let job = self.job_arc(id)?;
        let paused = lock_arc(&job).stage() == Stage::Paused;
        if paused && self.active_count() >= MAX_PARALLEL_JOBS {
            return Err(MediaError::Busy);
        }
        let mut job = lock_arc(&job);
        job.resume(binary)?;
        Ok(job.snapshot())
    }

    /// Cancel a job (kills the whole process tree).
    pub fn cancel(&self, id: &str) -> Result<JobSnapshot, MediaError> {
        {
            let accel = lock(&self.accelerated);
            if let Some(job) = accel.get(id) {
                job.cancel();
                return Ok(job.snapshot());
            }
        }
        let job = self.job_arc(id)?;
        let mut job = lock_arc(&job);
        job.cancel();
        Ok(job.snapshot())
    }

    /// Snapshot one job (polls first).
    pub fn snapshot(&self, id: &str) -> Result<JobSnapshot, MediaError> {
        {
            let accel = lock(&self.accelerated);
            if let Some(job) = accel.get(id) {
                return Ok(job.snapshot());
            }
        }
        let job = self.job_arc(id)?;
        let mut job = lock_arc(&job);
        job.poll();
        Ok(job.snapshot())
    }

    /// Snapshots of all jobs, ordered by id.
    pub fn snapshots(&self) -> Vec<JobSnapshot> {
        let jobs: Vec<Arc<Mutex<DelegateJob>>> = lock(&self.jobs).values().cloned().collect();
        let mut out: Vec<JobSnapshot> = jobs
            .iter()
            .map(|job| {
                let mut job = lock_arc(job);
                job.poll();
                job.snapshot()
            })
            .collect();
        {
            let accel = lock(&self.accelerated);
            for job in accel.values() {
                out.push(job.snapshot());
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Start an Accelerated job (docs/06 section 1): yt-dlp already
    /// probed; the engine downloads the chosen formats directly.
    /// `binary` is the managed yt-dlp used only for the automatic
    /// Delegate fallback. Fails with `Busy` at the max-2 cap.
    pub fn start_accelerated(
        &self,
        binary: &Path,
        spec: JobSpec,
        formats: Vec<crate::model::Format>,
        title: Option<String>,
        media_id: Option<String>,
    ) -> Result<String, MediaError> {
        spec.validate()?;
        if formats.is_empty() || formats.len() > 4 {
            return Err(MediaError::InvalidSpec(
                "accelerated job needs 1..=4 formats".into(),
            ));
        }
        let _guard = lock(&self.start_lock);
        if self.active_count() >= MAX_PARALLEL_JOBS {
            return Err(MediaError::Busy);
        }
        self.prune_terminal();
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("media-{n}");
        let ffmpeg = self
            .components
            .resolve_binary(crate::components::ComponentKind::Ffmpeg);
        let job = crate::accelerated::AcceleratedJob::start(
            id.clone(),
            spec,
            formats,
            crate::accelerated::AcceleratedParams {
                binary: binary.to_path_buf(),
                ffmpeg,
                title,
                media_id,
            },
        );
        lock(&self.accelerated).insert(id.clone(), job);
        Ok(id)
    }
}

/// Probe cache key (C2): hash of the full effective options — URL,
/// cookie mode *and value*, proxy, flat flag, JS runtime and binary —
/// so different accounts/proxies never share an entry, and the secret
/// itself is never stored in the key.
fn probe_cache_key(binary: &Path, url: &str, opts: &ProbeOptions) -> String {
    let mut hasher = Sha256::new();
    let mut field = |bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    };
    field(url.as_bytes());
    field(binary.to_string_lossy().as_bytes());
    match &opts.cookies {
        CookiesMode::None => field(b"none"),
        CookiesMode::Browser(name) => {
            field(b"browser");
            field(name.as_bytes());
        }
        CookiesMode::File(path) => {
            field(b"file");
            field(path.to_string_lossy().as_bytes());
        }
        CookiesMode::Header(value) => {
            field(b"header");
            field(value.as_bytes());
        }
    }
    field(opts.proxy.as_deref().unwrap_or("").as_bytes());
    field(if opts.flat_playlist {
        b"flat"
    } else {
        b"single"
    });
    field(
        opts.js_runtime
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
            .as_bytes(),
    );
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> JobSpec {
        JobSpec::new(
            "https://example.com/watch?v=1",
            "bv*+ba/b",
            PathBuf::from("/tmp/out"),
        )
    }

    #[test]
    fn spec_validation_rejects_injection_fields() {
        assert!(spec().validate().is_ok());
        let mut s = spec();
        s.url = "--exec=touch /tmp/pwn".into();
        assert!(s.validate().is_err());
        let mut s = spec();
        s.output_template = "../../evil/%(title)s.%(ext)s".into();
        assert!(s.validate().is_err());
        let mut s = spec();
        s.output_template = "/tmp/evil.%(ext)s".into();
        assert!(s.validate().is_err());
        let mut s = spec();
        s.output_template = "CON.%(ext)s".into();
        assert!(s.validate().is_err());
        let mut s = spec();
        s.audio_format = Some("mp3; rm -rf".into());
        assert!(s.validate().is_err());
        let mut s = spec();
        s.merge_output_format = Some("../../x".into());
        assert!(s.validate().is_err());
        let mut s = spec();
        s.subtitle_langs = vec!["en,fr".into()];
        assert!(s.validate().is_err());
        let mut s = spec();
        s.concurrent_fragments = 0;
        assert!(s.validate().is_err(), "fragments0: {:?}", s.validate());
        let mut s = spec();
        s.concurrent_fragments = 1_000_000_000;
        assert!(s.validate().is_err());
        let mut s = spec();
        s.proxy = Some("file:///etc/passwd".into());
        assert!(s.validate().is_err());
    }

    #[test]
    fn args_confine_template_and_dash_dash_url() {
        let mut s = spec();
        s.output_template = "../../evil.%(ext)s".into();
        let args = s.args(false);
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args[args.len() - 1], "https://example.com/watch?v=1");
        let joined = args.join(" ");
        assert!(!joined.contains("../../evil"), "{joined}");
        assert!(args.iter().any(|a| a == "--ignore-config"));
    }

    #[test]
    fn cache_key_separates_accounts_and_proxies() {
        let base = ProbeOptions::default();
        let mut a = base.clone();
        a.cookies = CookiesMode::Header("sid=account-a".into());
        let mut b = base.clone();
        b.cookies = CookiesMode::Header("sid=account-b".into());
        let mut c = base.clone();
        c.proxy = Some("http://proxy.example:8080".into());
        let bin = Path::new("/bin/yt-dlp");
        let url = "https://example.com/v";
        assert_ne!(probe_cache_key(bin, url, &a), probe_cache_key(bin, url, &b));
        assert_ne!(
            probe_cache_key(bin, url, &base),
            probe_cache_key(bin, url, &c)
        );
        assert_eq!(probe_cache_key(bin, url, &a), probe_cache_key(bin, url, &a));
        // The secret itself never appears in the key.
        assert!(!probe_cache_key(bin, url, &a).contains("account-a"));
    }

    #[test]
    fn destination_line_drives_audio_stage() {
        let mut job = DelegateJob::new("media-1".into(), spec());
        job.stage = Stage::Extracting;
        job.note_line(true, "[download] Destination: /tmp/out/song.m4a");
        assert_eq!(job.stage, Stage::DownloadingAudio);
        job.note_line(true, "[download] Destination: /tmp/out/movie.mp4");
        assert_eq!(job.stage, Stage::DownloadingVideo);
    }

    #[test]
    fn final_path_must_exist_under_output_dir() {
        let dir = std::env::temp_dir().join(format!("getrix-fp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("movie.mp4");
        std::fs::write(&file, b"x").unwrap();
        assert!(final_path_candidate(file.to_str().unwrap(), &dir).is_some());
        assert!(final_path_candidate("/etc/passwd.mp4", &dir).is_none());
        assert!(final_path_candidate("A banner ending in .mp4", &dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn reader_survives_invalid_utf8_and_long_lines() {
        let (tx, rx) = mpsc::sync_channel(16);
        let data: Vec<u8> = [vec![0xff, 0xfe, b'\n'], vec![b'x'; 200_000], vec![b'\n']].concat();
        let handle = spawn_reader(std::io::Cursor::new(data), tx).unwrap();
        handle.join().unwrap();
        let first = rx.recv().unwrap();
        assert!(first.contains('\u{fffd}'));
        let second = rx.recv().unwrap();
        assert!(second.len() <= MAX_OUTPUT_LINE + 32);
    }
}
