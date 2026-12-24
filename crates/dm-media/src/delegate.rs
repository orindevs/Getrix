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
use crate::model::{parse_progress_line, strip_ansi, strip_multiline_prefix, Progress};
use crate::probe::{
    run_probe, validate_cookies, validate_media_url, validate_proxy, CookiesMode, JsRuntime,
    ProbeOptions, ScopedCookies,
};
use crate::proc::{scrubbed_command, signal_tree};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

/// JSON progress template. yt-dlp parses `download:` as the
/// template TYPE and strips it, so the literal prefix must be in
/// the template body too ("download:download:{...}") or progress
/// lines arrive as bare JSON. Bare `NA` values are rewritten to
/// `:null` by `parse_progress_line` (Spike D finding).
pub const DOWNLOAD_TEMPLATE: &str = "download:download:{\"downloaded_bytes\":%(progress.downloaded_bytes)s,\"total_bytes\":%(progress.total_bytes)s,\"total_bytes_estimate\":%(progress.total_bytes_estimate)s,\"speed\":%(progress.speed)s,\"eta_seconds\":%(progress.eta)s,\"fragment_index\":%(progress.fragment_index)s,\"fragment_count\":%(progress.fragment_count)s,\"status\":\"%(progress.status)s\"}";

/// Default output template (docs/06 section 6).
pub const DEFAULT_OUTPUT_TEMPLATE: &str = "%(title)s [%(id)s].%(ext)s";

/// Everything needed to run one Delegate job. Argument arrays only —
/// never shell strings (AGENTS.md golden rule 6).
#[derive(Debug, Clone)]
pub struct JobSpec {
    /// Page/media URL.
    pub url: String,
    /// yt-dlp format selector (`bv+ba/b`, preset-expanded, …).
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
    /// Remove SponsorBlock segments (sponsor/self-promo/interaction).
    pub sponsorblock: bool,
    /// Download subtitles (manual and automatic captions).
    pub write_subtitles: bool,
    /// Embed subtitles into the output file (`--embed-subs`, ffmpeg).
    pub embed_subtitles: bool,
    /// Convert subtitles to this format (`srt`/`vtt`/`ass`/`lrc`,
    /// `--convert-subs`, ffmpeg).
    pub subtitle_format: Option<String>,
    /// YouTube player client that won the probe, remembered so the
    /// download starts from a working client (audit §2).
    pub player_client: Option<String>,
    /// Subtitle languages to fetch; empty means yt-dlp's default (all).
    pub subtitle_langs: Vec<String>,
    /// Authentication mode.
    pub cookies: CookiesMode,
    /// Proxy URL, when configured.
    pub proxy: Option<String>,
    /// JS runtime (`--js-runtimes deno:<path>` desktop,
    /// `quickjs:<path>` Android full flavor).
    pub js_runtime: Option<JsRuntime>,
    /// Managed ffmpeg location (`--ffmpeg-location`).
    pub ffmpeg_location: Option<PathBuf>,
    /// Concurrent fragments (default 4, docs/06 section 6).
    pub concurrent_fragments: u32,
    /// yt-dlp `--limit-rate` in bytes/sec; 0 = unlimited.
    pub speed_limit_bps: u64,
    /// Private-mode job: UI keeps it out of history; file is kept.
    pub private: bool,
    /// Extra child environment (tests use it for fake-binary modes).
    pub env_extra: Vec<(String, String)>,
    /// Video title from probe/quick sheet, for card + notification.
    pub title: Option<String>,
    /// Thumbnail URL from probe/quick sheet, persisted on the job so
    /// Home/history/notification show the real thumbnail (1.0.4).
    pub thumbnail: Option<String>,
    /// Friendly website name ("TikTok") for display + filename.
    pub site_name: Option<String>,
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
            sponsorblock: false,
            write_subtitles: false,
            embed_subtitles: false,
            subtitle_format: None,
            player_client: None,
            subtitle_langs: Vec::new(),
            cookies: CookiesMode::None,
            proxy: None,
            js_runtime: None,
            ffmpeg_location: None,
            concurrent_fragments: 4,
            speed_limit_bps: 0,
            private: false,
            env_extra: Vec::new(),
            title: None,
            thumbnail: None,
            site_name: None,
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
        if let Some(fmt) = &self.subtitle_format {
            if !matches!(fmt.as_str(), "srt" | "vtt" | "ass" | "lrc") {
                return Err(MediaError::InvalidSpec(format!(
                    "unsupported subtitle format: {fmt}"
                )));
            }
        }
        if let Some(client) = &self.player_client {
            if !matches!(
                client.as_str(),
                "default"
                    | "tv"
                    | "web_safari"
                    | "android_vr"
                    | "android"
                    | "ios"
                    | "web"
                    | "mweb"
                    | "tv_embedded"
                    | "web_embedded"
            ) {
                return Err(MediaError::InvalidSpec(format!(
                    "unsupported player client: {client}"
                )));
            }
        }
        if self.speed_limit_bps > 1_000_000_000_000 {
            return Err(MediaError::InvalidSpec(
                "speed limit must be 0..=1000000000000 bytes/sec".into(),
            ));
        }
        if !(1..=16).contains(&self.concurrent_fragments) {
            return Err(MediaError::InvalidSpec(
                "concurrent fragments must be 1..=16".into(),
            ));
        }
        Ok(())
    }

    /// True when this spec will run without ffmpeg: Android with no
    /// managed ffmpeg location (desktop may still find a system
    /// ffmpeg on PATH, so it is never gated on location alone).
    pub fn without_ffmpeg(&self) -> bool {
        cfg!(target_os = "android") && self.ffmpeg_location.is_none()
    }

    /// Honest caveats for what this spec will actually do, for the
    /// UI snapshot. Empty when nothing is downgraded/gated.
    pub fn warnings(&self) -> Vec<String> {
        self.warnings_for(self.without_ffmpeg())
    }

    fn warnings_for(&self, without_ffmpeg: bool) -> Vec<String> {
        if !without_ffmpeg {
            return Vec::new();
        }
        let mut warnings = Vec::new();
        if self.format_selector.contains('+') {
            warnings.push(
                "No merging on this device: downloading the best combined                  single file with audio instead of separate video+audio streams."
                    .into(),
            );
        }
        if self.audio_format.is_some() {
            warnings.push(
                "No audio conversion on this device: audio is saved in the                  site's original format."
                    .into(),
            );
        }
        if self.merge_output_format.is_some() {
            warnings.push("Merge container choice ignored: no ffmpeg on this device.".into());
        }
        if self.embed_thumbnail {
            warnings.push("Thumbnail embedding skipped: no ffmpeg on this device.".into());
        }
        if self.split_chapters {
            warnings.push("Chapter splitting skipped: no ffmpeg on this device.".into());
        }
        if self.sponsorblock {
            warnings.push("SponsorBlock removal skipped: no ffmpeg on this device.".into());
        }
        if self.embed_subtitles || self.subtitle_format.is_some() {
            warnings.push(
                "Subtitle embedding/conversion skipped: no ffmpeg on this device.                  Subtitles are saved as separate files."
                    .into(),
            );
        }
        warnings
    }

    /// Full yt-dlp argument array. `resume` adds `--continue` with the
    /// same output template (docs/06 section 6). Callers should run
    /// [`JobSpec::validate`] first; `args` still confines the output
    /// template and places `--` before the URL as defence in depth.
    pub fn args(&self, resume: bool) -> Vec<String> {
        self.args_for(resume, self.without_ffmpeg(), cfg!(target_os = "android"))
    }

    /// `args` with the platform facts explicit, so the Android
    /// containment behaviour is unit-testable on any host:
    /// `without_ffmpeg` gates every ffmpeg post-processor and
    /// downgrades merge selectors; `force_player_client` always
    /// passes the YouTube player-client list (Android has no JS
    /// runtime to trigger the desktop branch).
    fn args_for(
        &self,
        resume: bool,
        without_ffmpeg: bool,
        force_player_client: bool,
    ) -> Vec<String> {
        let template = if validate_output_template(&self.output_template).is_ok() {
            self.output_template.as_str()
        } else {
            DEFAULT_OUTPUT_TEMPLATE
        };
        let full_template = self.output_dir.join(template).display().to_string();
        let selector = if without_ffmpeg {
            downgrade_selector_without_ffmpeg(&self.format_selector)
        } else {
            self.format_selector.clone()
        };
        let mut args: Vec<String> = vec![
            "--ignore-config".into(),
            "--newline".into(),
            "--no-playlist".into(),
            "-f".into(),
            selector,
            "-o".into(),
            full_template,
            "--progress-template".into(),
            DOWNLOAD_TEMPLATE.into(),
            // Continuous progress: emit at most every 0.25 s
            // instead of yt-dlp's coarse default bursts, so the
            // card/notification tick ~2x per UI poll.
            "--progress-delta".into(),
            "0.25".into(),
            // Sanitized, bounded filenames: "Title - TikTok.mp4"
            // with <>:"/\\|?* stripped by yt-dlp itself.
            "--windows-filenames".into(),
            "--trim-filenames".into(),
            "180".into(),
            "--print".into(),
            "after_move:filepath".into(),
            // ROOT CAUSE of 0% "Checking link": --print implies
            // --quiet in yt-dlp, and quiet implies noprogress —
            // no Destination/progress lines were ever emitted.
            // --no-quiet + --progress restore them (verified
            // against the bundled yt-dlp + a real Instagram reel).
            "--no-quiet".into(),
            "--progress".into(),
            "--concurrent-fragments".into(),
            self.concurrent_fragments.clamp(1, 16).to_string(),
        ];
        // Every ffmpeg post-processor is gated when there is no
        // ffmpeg: sending the flag anyway fails the whole download
        // at post-processing time (audit §1). Plain subtitle
        // download needs no ffmpeg and stays.
        if !without_ffmpeg {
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
            if self.sponsorblock {
                args.push("--sponsorblock-remove".into());
                args.push("sponsor,selfpromo,interaction".into());
            }
            if self.embed_subtitles {
                args.push("--embed-subs".into());
            }
            if let Some(fmt) = &self.subtitle_format {
                args.push("--convert-subs".into());
                args.push(fmt.clone());
            }
        }
        if self.write_subtitles
            || (without_ffmpeg && (self.embed_subtitles || self.subtitle_format.is_some()))
        {
            args.push("--write-subs".into());
            args.push("--write-auto-subs".into());
            if !self.subtitle_langs.is_empty() {
                args.push("--sub-langs".into());
                args.push(self.subtitle_langs.join(","));
            }
        }
        if self.speed_limit_bps > 0 {
            args.push("--limit-rate".into());
            args.push(self.speed_limit_bps.to_string());
        }
        if resume {
            args.push("--continue".into());
        }
        #[cfg(feature = "play-safe")]
        {
            // High-2: downloads re-extract too; bind them to the
            // same extractor allowlist as probes so a link post /
            // shortener cannot reach YouTube/Twitch extractors.
            args.push("--use-extractors".into());
            args.push(crate::probe::PLAY_SAFE_EXTRACTOR_PATTERN.into());
        }
        args.extend(self.cookies.args());
        if let Some(proxy) = &self.proxy {
            args.push("--proxy".into());
            args.push(proxy.clone());
        }
        let is_youtube =
            crate::probe::url_host(&self.url).is_some_and(|h| crate::probe::is_youtube_host(&h));
        if let Some(runtime) = &self.js_runtime {
            args.push("--js-runtimes".into());
            args.push(runtime.arg());
            if is_youtube && runtime.needs_remote_ejs() {
                // EJS challenge scripts via remote component
                // (desktop Deno). Android QuickJS uses the
                // yt_dlp_ejs scripts bundled in the zipapp — no
                // runtime download.
                args.push("--remote-components".into());
                args.push("ejs:github".into());
            }
        }
        if is_youtube
            && (force_player_client || self.js_runtime.is_some() || self.player_client.is_some())
        {
            // Always on Android (no JS runtime there, audit §2), and
            // whenever the probe remembered a winning client: that
            // client goes first, then the usual fallbacks.
            args.push("--extractor-args".into());
            args.push(format!(
                "youtube:player_client={}",
                youtube_player_clients(self.player_client.as_deref())
            ));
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

/// Player-client list for a YouTube download: the probe-winning
/// client first (when remembered), then the standard fallbacks,
/// deduplicated.
pub fn youtube_player_clients(winning: Option<&str>) -> String {
    let mut clients: Vec<&str> = Vec::new();
    if let Some(client) = winning {
        clients.push(client);
    }
    for client in ["default", "tv", "web_safari"] {
        if !clients.contains(&client) {
            clients.push(client);
        }
    }
    clients.join(",")
}

/// Split a yt-dlp selector on `sep` at the top level only (not
/// inside `[...]` filters or `(...)` groups).
fn split_selector_top_level(selector: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth_bracket = 0i32;
    let mut depth_paren = 0i32;
    let mut start = 0;
    for (i, c) in selector.char_indices() {
        match c {
            '[' => depth_bracket += 1,
            ']' => depth_bracket -= 1,
            '(' => depth_paren += 1,
            ')' => depth_paren -= 1,
            _ if c == sep && depth_bracket == 0 && depth_paren == 0 => {
                parts.push(&selector[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&selector[start..]);
    parts
}

/// Rewrite a merge selector (`bv*+ba`, `137+140`, …) into the best
/// combined single-file equivalent, for platforms without ffmpeg.
/// Each `/` alternative containing `+` becomes `b` carrying the
/// video part's `[...]` filters (so height caps survive); exact
/// format-id pairs have no combined equivalent and become plain
/// `b`. Alternatives without `+` pass through. Duplicates collapse.
/// A selector with no `+` is returned unchanged.
pub fn downgrade_selector_without_ffmpeg(selector: &str) -> String {
    if !selector.contains('+') {
        return selector.to_owned();
    }
    let mut out: Vec<String> = Vec::new();
    for alternative in split_selector_top_level(selector, '/') {
        let alternative = alternative.trim();
        if alternative.is_empty() {
            continue;
        }
        let rewritten = if alternative.contains('+') {
            let first = split_selector_top_level(alternative, '+')
                .into_iter()
                .next()
                .unwrap_or("")
                .trim();
            // Keep the video part's filters: bv*[height<=720] -> b[height<=720].
            let filters: String = {
                let mut kept = String::new();
                let mut rest = first;
                while let Some(open) = rest.find('[') {
                    match rest[open..].find(']') {
                        Some(close) => {
                            kept.push_str(&rest[open..=open + close]);
                            rest = &rest[open + close + 1..];
                        }
                        None => break,
                    }
                }
                kept
            };
            format!("b{filters}")
        } else {
            alternative.to_owned()
        };
        if !out.contains(&rewritten) {
            out.push(rewritten);
        }
    }
    if out.is_empty() {
        "b".to_owned()
    } else {
        out.join("/")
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
    /// Android: a detached in-process writer is still running after
    /// pause/cancel. Resume is blocked while this is true.
    pub detached_running: bool,
    /// True when Resume will be accepted right now (paused and no
    /// detached writer still writing the partial file).
    pub can_resume: bool,
    /// Honest downgrade/gating caveats for this job (no-ffmpeg
    /// combined download, skipped embedding, …).
    pub warnings: Vec<String>,
    /// Private-mode job (kept out of history by the UI).
    pub private: bool,
    /// Applied `--limit-rate` bytes/sec; 0 = unlimited.
    pub speed_limit_bps: u64,
    /// Video title when known (probe/quick sheet/final filename).
    pub title: Option<String>,
    /// Real thumbnail URL when known.
    pub thumbnail: Option<String>,
    /// Friendly website name ("TikTok").
    pub site_name: Option<String>,
}

/// One running/paused Delegate job.
pub struct DelegateJob {
    id: String,
    spec: JobSpec,
    stage: Stage,
    progress: Progress,
    log: VecDeque<String>,
    child: Option<Child>,
    /// Android Chaquopy job completion (exit code); no child process.
    android_done: Option<mpsc::Receiver<i32>>,
    /// Completion receiver of a writer detached by pause/cancel:
    /// in-process Python cannot be signalled, so it keeps writing
    /// until it exits on its own. Tracked (not dropped) so resume
    /// can be blocked and the orphan output handled (audit §6.2).
    detached_done: Option<mpsc::Receiver<i32>>,
    /// Liveness of the current Android writer thread, readable
    /// without polling the receiver.
    writer_alive: Option<Arc<AtomicBool>>,
    /// Stop flag for the Android log-tail thread.
    tail_stop: Option<Arc<AtomicBool>>,
    out_rx: Option<mpsc::Receiver<String>>,
    err_rx: Option<mpsc::Receiver<String>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    final_path: Option<PathBuf>,
    error: Option<(ErrorKind, String)>,
    /// Bytes of finished streams (video before audio starts).
    completed_bytes: u64,
    completed_total: u64,
    /// Peak fraction (0..=1) of the current stream; estimates that
    /// grow mid-stream must not move progress backwards.
    stream_peak: f64,
    /// Peak weighted overall percent (0..=100), monotonic.
    overall_peak: f64,
    seen_destinations: Vec<String>,
    current_is_audio: bool,
    /// Domain-scoped cookie file guard for the running job
    /// (extension Header cookies); dropped when the writer exits.
    scoped_cookies: Option<ScopedCookies>,
    /// Removed by the user while a detached Android writer is
    /// still running: hidden from snapshots, retained until the
    /// writer exits so its partial output can be cleaned up
    /// instead of orphaned (and still consuming data unseen).
    removed: bool,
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
            android_done: None,
            detached_done: None,
            writer_alive: None,
            tail_stop: None,
            out_rx: None,
            err_rx: None,
            readers: Vec::new(),
            final_path: None,
            error: None,
            completed_bytes: 0,
            completed_total: 0,
            stream_peak: 0.0,
            overall_peak: 0.0,
            seen_destinations: Vec::new(),
            current_is_audio: false,
            scoped_cookies: None,
            removed: false,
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

    /// True while a child process — or a detached Android writer —
    /// is alive. Detached writers count against the parallel cap:
    /// pause/resume cycles must not stack unbounded Python threads.
    pub fn is_running(&self) -> bool {
        self.child.is_some() || self.android_done.is_some() || self.detached_running()
    }

    /// True while a pause/cancel-detached Android writer is still
    /// writing the partial file.
    pub fn detached_running(&self) -> bool {
        self.writer_alive
            .as_ref()
            .is_some_and(|alive| alive.load(Ordering::SeqCst))
            && self.detached_done.is_some()
    }

    fn stop_tail(&mut self) {
        if let Some(stop) = &self.tail_stop {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// Spawn yt-dlp. `resume=true` passes `--continue`.
    pub fn start(&mut self, binary: &Path, resume: bool) -> Result<(), MediaError> {
        if self.child.is_some() {
            return Ok(());
        }
        // A detached Android writer still owns the partial file:
        // starting a second writer on it corrupts both (audit §6.2).
        self.poll_detached();
        if self.detached_running() {
            return Err(MediaError::WriterStillRunning);
        }
        if self.stage.is_terminal() {
            return Err(MediaError::InvalidSpec(
                "a finished/cancelled job cannot be restarted".into(),
            ));
        }
        self.spec.validate()?;
        // Extension header cookies become a domain-scoped cookies
        // file for this job's page host (Medium-9); the guard lives
        // on the job until the writer exits.
        let scoped = self.spec.cookies.scoped_for(&self.spec.url)?;
        let mut spec = self.spec.clone();
        spec.cookies = scoped.mode().clone();
        let args = spec.args(resume);
        self.scoped_cookies = Some(scoped);
        #[cfg(target_os = "android")]
        {
            let _ = binary;
            if self.android_done.is_some() {
                return Ok(());
            }
            let _ = std::fs::create_dir_all(&self.spec.output_dir);
            let log_path = self
                .spec
                .output_dir
                .join(format!(".getrix-media-{}.log", self.id));
            let _ = std::fs::remove_file(&log_path);
            let (out_tx, out_rx) = mpsc::sync_channel::<String>(OUTPUT_CHANNEL_CAP);
            let (done_tx, done_rx) = mpsc::channel::<i32>();
            // Tail the streaming log written by the Python tee. The
            // stop flag ends the thread on terminal stage / detached
            // writer exit instead of waking every 300 ms forever.
            let tail_path = log_path.clone();
            let tail_tx = out_tx.clone();
            let tail_stop = Arc::new(AtomicBool::new(false));
            let tail_stop_thread = tail_stop.clone();
            if let Ok(h) = std::thread::Builder::new()
                .name("getrix-media-tail".into())
                .spawn(move || {
                    use std::io::{Read as _, Seek as _, SeekFrom};
                    let mut pos: u64 = 0;
                    let mut buf: Vec<u8> = Vec::new();
                    loop {
                        if tail_stop_thread.load(Ordering::SeqCst) {
                            return;
                        }
                        match std::fs::File::open(&tail_path) {
                            Ok(mut f) => {
                                // Log recreated/truncated (resume):
                                // restart from the beginning instead
                                // of waiting past EOF forever.
                                if f.metadata().map(|m| m.len()).unwrap_or(0) < pos {
                                    pos = 0;
                                    buf.clear();
                                }
                                let _ = f.seek(SeekFrom::Start(pos));
                                // Byte-based lossy decode: read_to_string
                                // failed wholesale on a multi-byte char
                                // split across reads (emoji titles),
                                // wedging pos and freezing progress.
                                let mut chunk = Vec::new();
                                if let Ok(n) = f.read_to_end(&mut chunk) {
                                    if n > 0 {
                                        pos += n as u64;
                                        buf.extend_from_slice(&chunk);
                                        // Split on \n and bare \r: progress
                                        // printers may use either.
                                        while let Some(i) =
                                            buf.iter().position(|b| *b == b'\n' || *b == b'\r')
                                        {
                                            let line: Vec<u8> = buf.drain(..=i).collect();
                                            let text = String::from_utf8_lossy(&line);
                                            let text = text.trim_end();
                                            if text.is_empty() {
                                                continue;
                                            }
                                            match tail_tx.try_send(text.to_owned()) {
                                                Ok(()) => {}
                                                // Full: drop the line, keep tailing.
                                                Err(mpsc::TrySendError::Full(_)) => {}
                                                Err(mpsc::TrySendError::Disconnected(_)) => return,
                                            }
                                        }
                                        // Bound a never-terminated line.
                                        if buf.len() > MAX_OUTPUT_LINE {
                                            buf.clear();
                                        }
                                    }
                                }
                            }
                            Err(_) => {}
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                })
            {
                self.readers.push(h);
            }
            let log_str = log_path.to_string_lossy().into_owned();
            self.tail_stop = Some(tail_stop);
            let writer_alive = Arc::new(AtomicBool::new(true));
            let writer_alive_thread = writer_alive.clone();
            std::thread::Builder::new()
                .name("getrix-media-android".into())
                .spawn(move || {
                    let code = match crate::android::run_ytdlp(&args, &log_str, None) {
                        Ok((code, output)) => {
                            for line in output.lines() {
                                let _ = out_tx.try_send(line.to_owned());
                            }
                            code
                        }
                        Err(e) => {
                            let _ = out_tx.try_send(format!("ERROR: {e:?}"));
                            1
                        }
                    };
                    writer_alive_thread.store(false, Ordering::SeqCst);
                    let _ = done_tx.send(code);
                })
                .map_err(|e| MediaError::Spawn(e.to_string()))?;
            self.writer_alive = Some(writer_alive);
            self.android_done = Some(done_rx);
            self.out_rx = Some(out_rx);
            self.stage = Stage::Extracting;
            self.error = None;
            return Ok(());
        }
        #[cfg(target_os = "android")]
        unreachable!("android start returns above");
        #[allow(unreachable_code)]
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
        self.poll_detached();
    }

    /// Reap a pause/cancel-detached Android writer once it actually
    /// exits: stop the tail thread, unblock resume, and settle the
    /// stage honestly — a writer that finished while "paused"
    /// completes the job; one that finished after cancel has its
    /// orphan output quarantined instead of appearing from nowhere.
    fn poll_detached(&mut self) {
        let Some(rx) = &self.detached_done else {
            return;
        };
        let code = match rx.try_recv() {
            Ok(code) => Some(code),
            Err(mpsc::TryRecvError::Disconnected) => None,
            Err(mpsc::TryRecvError::Empty) => return,
        };
        self.detached_done = None;
        self.scoped_cookies = None;
        self.drain();
        self.stop_tail();
        match self.stage {
            Stage::Paused if code == Some(0) && self.final_path.is_some() => {
                self.stage = Stage::Done;
            }
            Stage::Cancelled => self.quarantine_orphan(),
            _ => {}
        }
    }

    /// Rename a cancelled job's completed-after-detach output to
    /// `<name>.cancelled-orphan` so it is neither silently kept as
    /// a finished download nor silently deleted.
    fn quarantine_orphan(&mut self) {
        let Some(path) = self.final_path.take() else {
            return;
        };
        if !path.is_file() {
            return;
        }
        let mut orphan = path.clone().into_os_string();
        orphan.push(".cancelled-orphan");
        let orphan = PathBuf::from(orphan);
        if std::fs::rename(&path, &orphan).is_ok() {
            self.log.push_back(format!(
                "download finished after cancel; output quarantined as {}",
                orphan.display()
            ));
            while self.log.len() > LOG_TAIL_LINES {
                self.log.pop_front();
            }
        } else {
            self.final_path = Some(path);
        }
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
        if let Some(rx) = &self.android_done {
            match rx.try_recv() {
                Ok(code) => {
                    self.android_done = None;
                    self.scoped_cookies = None;
                    self.drain();
                    self.stop_tail();
                    if code == 0 {
                        self.stage = Stage::Done;
                    } else {
                        let tail: Vec<String> = self.log.iter().cloned().collect();
                        let kind = classify(&tail.join("\n"));
                        self.error = Some((kind, format!("exit status: {code}")));
                        self.stage = Stage::Failed;
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.android_done = None;
                    self.scoped_cookies = None;
                    self.stop_tail();
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            return;
        }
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
        self.scoped_cookies = None;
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

    fn expects_two_streams(&self) -> bool {
        self.spec.format_selector.contains('+') && !self.spec.without_ffmpeg()
    }

    /// Weighted, monotonic overall percent: video 0-85, audio
    /// 85-95, merging 97, finishing 99, done 100. Single-stream
    /// jobs use 0-95 then merge/finish. Never goes backwards.
    fn refresh_overall(&mut self) {
        let two = self.expects_two_streams();
        let overall = match self.stage {
            Stage::Done => 100.0,
            Stage::Merging => 97.0,
            Stage::PostProcessing => 99.0,
            Stage::DownloadingAudio if two && self.completed_bytes > 0 => {
                85.0 + self.stream_peak * 10.0
            }
            Stage::DownloadingVideo if two => self.stream_peak * 85.0,
            Stage::Queued | Stage::Extracting => self.overall_peak,
            _ => self.stream_peak * 95.0,
        };
        let capped = if self.stage == Stage::Done {
            100.0
        } else {
            overall.min(99.0)
        };
        self.overall_peak = self.overall_peak.max(capped);
    }

    fn phase_label(&self) -> &'static str {
        match self.stage {
            Stage::Queued => "Queued",
            Stage::Extracting => "Checking link",
            Stage::DownloadingVideo => "Downloading video",
            Stage::DownloadingAudio => "Downloading audio",
            Stage::Merging => "Merging",
            Stage::PostProcessing => "Finishing",
            Stage::Done => "Done",
            Stage::Failed => "Failed",
            Stage::Paused => "Paused",
            Stage::Cancelled => "Cancelled",
        }
    }

    fn note_line(&mut self, stdout: bool, line: &str) {
        let clean = redact(line);
        self.log.push_back(clean);
        while self.log.len() > LOG_TAIL_LINES {
            self.log.pop_front();
        }
        // Progress/destination/merger lines are parsed from both
        // streams: yt-dlp routes some of them to stderr depending
        // on version/flags, and ignoring stderr left jobs stuck at
        // "Checking link" 0% while bytes were already flowing.
        let _ = stdout;
        // Normalize for matching: ANSI colour codes and yt-dlp's
        // multiline "1: "/"2: " stream prefix must not hide
        // progress/Destination/Merger lines (fragmented downloads
        // sat at 0% "Checking link" because of the prefix).
        let normalized = strip_ansi(line.trim());
        let line = strip_multiline_prefix(normalized.trim());
        // A detached writer's late output must never resurrect a
        // Paused/Cancelled/terminal job into Merging/PostProcessing
        // (audit §6.2). Log, progress and final_path still update:
        // final_path is how a finished-while-paused or orphaned
        // output is settled when the writer exits.
        let stage_locked = self.stage.is_terminal() || self.stage == Stage::Paused;
        if let Some(progress) = parse_progress_line(line) {
            // The template carries no filename: keep the Destination
            // name instead of wiping it every progress line (that
            // also broke audio/video stage detection, 1.0.4).
            let filename = self.progress.filename.clone();
            self.progress = progress;
            if self.progress.filename.is_none() {
                self.progress.filename = filename;
            }
            if let Some(frac) = stream_fraction(&self.progress) {
                self.stream_peak = self.stream_peak.max(frac);
            }
            if self.progress.status.as_deref() == Some("finished") {
                self.stream_peak = 1.0;
            }
            if !stage_locked
                && matches!(
                    self.stage,
                    Stage::Queued
                        | Stage::Extracting
                        | Stage::DownloadingVideo
                        | Stage::DownloadingAudio
                )
            {
                self.stage = if self.current_is_audio
                    || is_audio_filename(self.progress.filename.as_deref())
                {
                    Stage::DownloadingAudio
                } else {
                    Stage::DownloadingVideo
                };
            }
            self.refresh_overall();
            return;
        }
        if line.contains("[Merger]") || line.contains("Merging formats") {
            if !stage_locked {
                self.stage = Stage::Merging;
            }
            self.refresh_overall();
        } else if line.contains("[ExtractAudio]")
            || line.contains("Post-processing")
            || line.contains("[VideoConvertor]")
            || line.contains("[EmbedThumbnail]")
        {
            if !stage_locked {
                self.stage = Stage::PostProcessing;
            }
            self.refresh_overall();
        } else if let Some(dest) = destination_candidate(line) {
            // `[download] Destination: <path>` — a NEW destination is
            // the second stream (audio): bank the finished stream's
            // bytes and reset per-stream progress so overall percent
            // is weighted, never restarting near 0 (1.0.4 root cause
            // of "~50% then complete": raw per-stream bytes replaced
            // the video totals when audio started).
            if !self.seen_destinations.contains(&dest) {
                if !self.seen_destinations.is_empty() {
                    let banked = self
                        .progress
                        .total_bytes
                        .or(self.progress.total_bytes_estimate)
                        .unwrap_or_else(|| self.progress.downloaded_bytes.unwrap_or(0));
                    self.completed_bytes = self.completed_bytes.saturating_add(banked);
                    self.completed_total = self.completed_total.saturating_add(banked);
                    self.stream_peak = 0.0;
                    self.progress.downloaded_bytes = Some(0);
                    self.progress.total_bytes = None;
                    self.progress.total_bytes_estimate = None;
                    self.progress.speed = None;
                    self.progress.eta_seconds = None;
                    self.progress.fragment_index = None;
                    self.progress.fragment_count = None;
                }
                self.seen_destinations.push(dest.clone());
            }
            self.current_is_audio = is_audio_filename(Some(&dest));
            self.progress.filename = Some(dest.clone());
            if !stage_locked {
                self.stage = if self.current_is_audio {
                    Stage::DownloadingAudio
                } else {
                    Stage::DownloadingVideo
                };
            }
            self.refresh_overall();
        } else if let Some(path) = final_path_candidate(line, &self.spec.output_dir) {
            // `after_move:filepath` prints the finished file's path.
            self.final_path = Some(path);
        } else if line.starts_with("[download]") && !stage_locked {
            // Any other `[download]` line (fragment counts, resume
            // notices) means extraction is over and bytes are
            // moving — leave "Checking link" even if the first
            // progress-template line has not landed yet.
            if matches!(self.stage, Stage::Queued | Stage::Extracting) {
                self.stage = if self.current_is_audio {
                    Stage::DownloadingAudio
                } else {
                    Stage::DownloadingVideo
                };
                self.refresh_overall();
            }
        }
    }

    /// Pause: SIGINT the process group, 2 s grace, then SIGKILL
    /// (docs/06 section 6). The job stays resumable via `--continue`.
    pub fn pause(&mut self) {
        self.poll();
        if self.android_done.is_some() {
            // In-process Python cannot be signalled; mark paused and
            // detach — but keep tracking the writer. Resume stays
            // blocked (WriterStillRunning / snapshot.can_resume =
            // false) until it actually exits, so --continue never
            // puts a second writer on the same partial file. The
            // tail thread keeps running so final_path is captured
            // if the writer finishes while paused.
            self.detached_done = self.android_done.take();
            if self.stage != Stage::Done {
                self.stage = Stage::Paused;
            }
            return;
        }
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
        self.scoped_cookies = None;
        if self.stage != Stage::Done {
            self.stage = Stage::Paused;
        }
    }

    /// Resume a paused job with `--continue` (same output template).
    pub fn resume(&mut self, binary: &Path) -> Result<(), MediaError> {
        if self.child.is_some() {
            return Ok(());
        }
        self.poll_detached();
        if self.detached_running() {
            return Err(MediaError::WriterStillRunning);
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
        if self.android_done.is_some() {
            // Detach but keep tracking: when the writer exits, its
            // orphan output is quarantined (poll_detached) and the
            // tail thread stops. Until then it counts as running.
            self.detached_done = self.android_done.take();
            self.stage = Stage::Cancelled;
            return;
        }
        if self.detached_done.is_some() {
            // Paused with the writer still detached: cancelling just
            // re-labels it; poll_detached quarantines the orphan
            // output and stops the tail when the writer exits.
            self.stage = Stage::Cancelled;
            return;
        }
        if self.stage.is_terminal() {
            self.stop_tail();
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
        self.stop_tail();
        self.scoped_cookies = None;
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
        let mut progress = self.progress.clone();
        // Aggregate bytes across streams; hide the total while a
        // second stream is still to come (it would read 100% of the
        // video alone). Overall percent is the weighted peak.
        let current_dl = progress.downloaded_bytes.unwrap_or(0);
        if self.completed_bytes > 0 || progress.downloaded_bytes.is_some() {
            progress.downloaded_bytes = Some(self.completed_bytes.saturating_add(current_dl));
        }
        let awaiting_second = self.expects_two_streams()
            && self.seen_destinations.len() < 2
            && self.stage == Stage::DownloadingVideo;
        progress.total_bytes = if awaiting_second {
            None
        } else {
            match (self.completed_total, progress.total_bytes) {
                (0, t) => t,
                (done, Some(t)) => Some(done.saturating_add(t)),
                (done, None) => Some(done),
            }
        };
        if self.stage == Stage::DownloadingVideo && self.expects_two_streams() {
            // ETA covers audio + merge too, not just the video stream.
            progress.eta_seconds = progress.eta_seconds.map(|e| e * 1.18 + 2.0);
        }
        // Downloading with bytes flowing but no known total or
        // fragment count: report no percent (card shows bytes +
        // speed, indeterminate bar) instead of a stuck 0%.
        let unknown_total = matches!(
            self.stage,
            Stage::DownloadingVideo | Stage::DownloadingAudio
        ) && self.overall_peak <= 0.0
            && progress.downloaded_bytes.is_some_and(|b| b > 0)
            && progress.total_bytes.is_none()
            && progress.fragment_count.is_none();
        progress.overall_percent = if unknown_total {
            None
        } else if self.stage == Stage::Done {
            Some(100.0)
        } else {
            Some(self.overall_peak)
        };
        progress.phase = Some(self.phase_label().to_string());
        JobSnapshot {
            mode: "delegate".to_string(),
            id: self.id.clone(),
            url: self.spec.url.clone(),
            state: self.stage.as_str().to_string(),
            progress,
            final_path: self.final_path.clone(),
            error_kind,
            error_message,
            error_action,
            log_tail: self.log.iter().cloned().collect(),
            format_selector: self.spec.format_selector.clone(),
            cookies_mode: self.spec.cookies.describe(),
            output_dir: self.spec.output_dir.clone(),
            detached_running: self.detached_running(),
            can_resume: self.stage == Stage::Paused && !self.detached_running(),
            warnings: self.spec.warnings(),
            private: self.spec.private,
            speed_limit_bps: self.spec.speed_limit_bps,
            title: self.spec.title.clone().or_else(|| {
                self.final_path
                    .as_ref()
                    .and_then(|p| p.file_stem())
                    .map(|s| s.to_string_lossy().into_owned())
            }),
            thumbnail: self.spec.thumbnail.clone(),
            site_name: self
                .spec
                .site_name
                .clone()
                .or_else(|| Some(crate::model::site_name_for_url(&self.spec.url))),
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
/// Fraction of the current stream from bytes (exact or estimate)
/// or fragments, whichever yt-dlp reported.
fn stream_fraction(p: &Progress) -> Option<f64> {
    if let (Some(dl), Some(total)) = (p.downloaded_bytes, p.total_bytes.or(p.total_bytes_estimate))
    {
        if total > 0 {
            return Some((dl as f64 / total as f64).clamp(0.0, 1.0));
        }
    }
    if let (Some(i), Some(n)) = (p.fragment_index, p.fragment_count) {
        if n > 0 {
            return Some((i as f64 / n as f64).clamp(0.0, 1.0));
        }
    }
    None
}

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
    /// URL -> probe-winning YouTube player client (audit §2), so a
    /// later media_download for the same URL reuses it even when
    /// the download payload does not carry it.
    player_clients: Mutex<HashMap<String, (Instant, String)>>,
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
            player_clients: Mutex::new(HashMap::new()),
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
                    let info = info.clone();
                    drop(cache);
                    self.remember_player_client(url, &info);
                    return Ok(info);
                }
            }
        }
        let info = run_probe(binary, url, opts)?;
        self.remember_player_client(url, &info);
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

    fn remember_player_client(&self, url: &str, info: &MediaInfo) {
        let Some(client) = &info.probe_player_client else {
            return;
        };
        let mut map = lock(&self.player_clients);
        map.retain(|_, (at, _)| at.elapsed() < PROBE_CACHE_TTL);
        if map.len() >= MAX_PROBE_CACHE_ENTRIES {
            map.clear();
        }
        map.insert(url.to_owned(), (Instant::now(), client.clone()));
    }

    /// Probe-winning YouTube player client remembered for `url`,
    /// when a probe succeeded within the cache TTL.
    pub fn remembered_player_client(&self, url: &str) -> Option<String> {
        let map = lock(&self.player_clients);
        map.get(url)
            .filter(|(at, _)| at.elapsed() < PROBE_CACHE_TTL)
            .map(|(_, client)| client.clone())
    }

    /// Start a Delegate download. Returns the job id. Fails with
    /// `Busy` when 2 jobs are already running (docs/06 section 6).
    #[allow(unused_mut)] // mut used on Android (per-job output dir)
    pub fn start_download(&self, binary: &Path, mut spec: JobSpec) -> Result<String, MediaError> {
        spec.validate()?;
        let _guard = lock(&self.start_lock);
        if self.active_count() >= MAX_PARALLEL_JOBS {
            return Err(MediaError::Busy);
        }
        self.prune_terminal();
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("media-{n}");
        // Android: per-job output folder so two videos with the same
        // title never overwrite / "already downloaded"-skip each
        // other; publishing dedupes the visible copy as (1), (2)…
        #[cfg(target_os = "android")]
        {
            spec.output_dir = spec.output_dir.join(".jobs").join(&id);
        }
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
                .filter(|(_, job)| {
                    let mut job = lock_arc(job);
                    job.poll();
                    // Never prune a cancelled job whose detached
                    // writer is still running: its orphan output
                    // still needs quarantining when it exits.
                    job.stage().is_terminal() && !job.detached_running()
                })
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
        {
            let mut job = lock_arc(&job);
            job.poll();
            if job.detached_running() {
                return Err(MediaError::WriterStillRunning);
            }
        }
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
        // Prune user-removed jobs whose detached writer has now
        // exited, cleaning their per-job partial folder.
        {
            let mut jobs = lock(&self.jobs);
            let done: Vec<String> = jobs
                .iter()
                .filter_map(|(id, job)| {
                    let mut job = lock_arc(job);
                    job.poll();
                    (job.removed && !job.detached_running()).then(|| id.clone())
                })
                .collect();
            for id in done {
                if let Some(job) = jobs.remove(&id) {
                    let job = lock_arc(&job);
                    // Only the Android per-job folder (.jobs/<id>)
                    // is ours to delete; never a user save folder.
                    if job
                        .spec
                        .output_dir
                        .components()
                        .any(|c| c.as_os_str() == ".jobs")
                    {
                        let _ = std::fs::remove_dir_all(&job.spec.output_dir);
                    }
                }
            }
        }
        let jobs: Vec<Arc<Mutex<DelegateJob>>> = lock(&self.jobs).values().cloned().collect();
        let mut out: Vec<JobSnapshot> = jobs
            .iter()
            .filter_map(|job| {
                let mut job = lock_arc(job);
                job.poll();
                (!job.removed).then(|| job.snapshot())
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

    /// Remove a job from history (file handling is the caller's).
    /// Active jobs are cancelled first. False when unknown.
    pub fn remove(&self, id: &str) -> bool {
        let accel = lock(&self.accelerated).remove(id);
        if let Some(job) = accel {
            job.cancel();
            return true;
        }
        let job = lock(&self.jobs).get(id).cloned();
        if let Some(job) = job {
            let mut job = lock_arc(&job);
            job.cancel();
            if job.detached_running() {
                // Android writer cannot be killed in-process: hide
                // the job now, retain it until the writer exits
                // (snapshots() prunes + cleans partials). Dropping
                // it here orphaned a still-downloading writer.
                job.removed = true;
            } else {
                drop(job);
                lock(&self.jobs).remove(id);
            }
            return true;
        }
        false
    }

    /// Point a finished job at its renamed file (history record).
    pub fn rename_final(&self, id: &str, new_path: PathBuf) -> bool {
        if let Ok(job) = self.job_arc(id) {
            let mut job = lock_arc(&job);
            if job.final_path.is_some() {
                job.final_path = Some(new_path);
                return true;
            }
        }
        false
    }

    /// Title/thumbnail from a cached probe of this URL, when the
    /// download request itself did not carry them.
    pub fn cached_probe_meta(&self, url: &str) -> Option<(Option<String>, Option<String>)> {
        let cache = lock(&self.cache);
        cache.values().find_map(|(_, info)| {
            let matches = info.webpage_url.as_deref() == Some(url)
                || info.extra.get("original_url").and_then(|v| v.as_str()) == Some(url);
            matches.then(|| (info.title.clone(), info.thumbnail.clone()))
        })
    }

    /// Full cached probe for this URL, when one is still fresh.
    /// Lets `media_download` rewrite a lone video-only format id
    /// into a video+audio merge without re-probing (a re-probe
    /// would queue behind the global yt-dlp lock and stall the
    /// job at "Checking link").
    pub fn cached_probe_info(&self, url: &str) -> Option<MediaInfo> {
        let cache = lock(&self.cache);
        cache.values().find_map(|(at, info)| {
            let matches = info.webpage_url.as_deref() == Some(url)
                || info.extra.get("original_url").and_then(|v| v.as_str()) == Some(url);
            (matches && at.elapsed() < PROBE_CACHE_TTL).then(|| info.clone())
        })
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
        // The spec's ffmpeg wins: on Android it is the bundled
        // libffmpeg.so, which the component registry does not know.
        let ffmpeg = spec.ffmpeg_location.clone().or_else(|| {
            self.components
                .resolve_binary(crate::components::ComponentKind::Ffmpeg)
        });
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
            .map(|runtime| runtime.arg())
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
            "bv+ba/b",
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
        // --print implies --quiet+noprogress in yt-dlp; without
        // these the progress template never fires (0% bug).
        assert!(args.iter().any(|a| a == "--no-quiet"), "{joined}");
        assert!(args.iter().any(|a| a == "--progress"), "{joined}");
        assert!(args.iter().any(|a| a == "--newline"), "{joined}");
    }

    #[test]
    fn args_include_limit_rate_only_when_set() {
        let mut s = spec();
        assert!(!s.args(false).iter().any(|a| a == "--limit-rate"));
        s.speed_limit_bps = 123_456;
        s.private = true;
        let args = s.args(true);
        let pos = args.iter().position(|a| a == "--limit-rate").unwrap();
        assert_eq!(args[pos + 1], "123456");
        assert!(s.validate().is_ok());
        s.speed_limit_bps = 1_000_000_000_001;
        assert!(s.validate().is_err());
    }

    #[test]
    fn overall_progress_weighted_and_monotonic_across_streams() {
        // 1.0.4: video 0-85%, audio 85-95%, merge 97% — never the
        // old "~50% then complete" per-stream jump.
        let mut job = DelegateJob::new("media-t".into(), spec());
        job.note_line(
            true,
            "[download] Destination: /tmp/out/Title - TikTok.f137.mp4",
        );
        job.note_line(true, r#"download:{"downloaded_bytes":500,"total_bytes":1000,"total_bytes_estimate":null,"speed":100.0,"eta_seconds":5,"fragment_index":null,"fragment_count":null,"status":"downloading"}"#);
        let snap = job.snapshot();
        assert_eq!(snap.progress.overall_percent, Some(42.5));
        assert_eq!(snap.progress.phase.as_deref(), Some("Downloading video"));
        assert_eq!(
            snap.progress.total_bytes, None,
            "total hidden until audio known"
        );
        job.note_line(true, r#"download:{"downloaded_bytes":1000,"total_bytes":1000,"total_bytes_estimate":null,"speed":100.0,"eta_seconds":0,"fragment_index":null,"fragment_count":null,"status":"finished"}"#);
        assert_eq!(job.snapshot().progress.overall_percent, Some(85.0));
        // Audio stream starts: raw bytes reset, overall must not.
        job.note_line(
            true,
            "[download] Destination: /tmp/out/Title - TikTok.f140.m4a",
        );
        job.note_line(true, r#"download:{"downloaded_bytes":50,"total_bytes":100,"total_bytes_estimate":null,"speed":50.0,"eta_seconds":1,"fragment_index":null,"fragment_count":null,"status":"downloading"}"#);
        let snap = job.snapshot();
        assert_eq!(snap.progress.overall_percent, Some(90.0));
        assert_eq!(snap.progress.phase.as_deref(), Some("Downloading audio"));
        assert_eq!(snap.progress.downloaded_bytes, Some(1050));
        assert_eq!(snap.progress.total_bytes, Some(1100));
        // Estimate grows: percent must not go backwards.
        job.note_line(true, r#"download:{"downloaded_bytes":50,"total_bytes":null,"total_bytes_estimate":10000,"speed":50.0,"eta_seconds":9,"fragment_index":null,"fragment_count":null,"status":"downloading"}"#);
        assert_eq!(job.snapshot().progress.overall_percent, Some(90.0));
        job.note_line(
            true,
            "[Merger] Merging formats into \"/tmp/out/Title - TikTok.mp4\"",
        );
        let snap = job.snapshot();
        assert_eq!(snap.progress.overall_percent, Some(97.0));
        assert_eq!(snap.progress.phase.as_deref(), Some("Merging"));
    }

    #[test]
    fn site_names_for_filenames() {
        use crate::model::site_name_for_url;
        assert_eq!(
            site_name_for_url("https://www.tiktok.com/@a/video/1"),
            "TikTok"
        );
        assert_eq!(site_name_for_url("https://vm.tiktok.com/x"), "TikTok");
        assert_eq!(
            site_name_for_url("https://www.instagram.com/reel/x"),
            "Instagram"
        );
        assert_eq!(site_name_for_url("https://example.com/v"), "Example");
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
    fn checking_link_transitions_on_stderr_progress_and_download_lines() {
        // Regression: jobs stuck at "Checking link" 0% while yt-dlp
        // was already downloading — progress lines arriving on
        // stderr were dropped, and no stage change happened until
        // a Destination line.
        let mut job = DelegateJob::new("media-1".into(), spec());
        job.stage = Stage::Extracting;
        job.note_line(false, "[download] Downloading item 1 of 1");
        assert_eq!(job.stage, Stage::DownloadingVideo);
        job.note_line(
            false,
            r#"download:{"downloaded_bytes":250,"total_bytes":1000,"total_bytes_estimate":null,"speed":100.0,"eta_seconds":7,"fragment_index":null,"fragment_count":null,"status":"downloading"}"#,
        );
        let snap = job.snapshot();
        assert_eq!(snap.state, "downloading_video");
        assert_eq!(snap.progress.phase.as_deref(), Some("Downloading video"));
        assert!(snap.progress.overall_percent.unwrap() > 0.0);
        assert_eq!(snap.progress.downloaded_bytes, Some(250));
        // Merger line on stderr also lands.
        job.note_line(false, "[Merger] Merging formats into \"/tmp/out/x.mp4\"");
        assert_eq!(job.stage, Stage::Merging);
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

    #[test]
    fn downgrade_selector_without_ffmpeg_cases() {
        // Presets: combined fallback, height cap preserved, deduped.
        assert_eq!(downgrade_selector_without_ffmpeg("bv*+ba/b"), "b");
        assert_eq!(
            downgrade_selector_without_ffmpeg(
                "bv*[height<=1080]+ba/b[height<=1080]/b[height<=1080]"
            ),
            "b[height<=1080]"
        );
        assert_eq!(
            downgrade_selector_without_ffmpeg("bv*[height<=720][ext=mp4]+ba[ext=m4a]"),
            "b[height<=720][ext=mp4]"
        );
        // Custom exact-id pair with no '/' fallback (audit §1):
        // previously sent through and failed at merge time.
        assert_eq!(downgrade_selector_without_ffmpeg("137+140"), "b");
        assert_eq!(downgrade_selector_without_ffmpeg("137+140/18"), "b/18");
        // Current presets (portrait-aware caps) downgrade to
        // combined equivalents, portrait leg first.
        assert_eq!(
            downgrade_selector_without_ffmpeg(crate::model::preset_selector("best").unwrap()),
            "b"
        );
        assert_eq!(
            downgrade_selector_without_ffmpeg(crate::model::preset_selector("1080p").unwrap()),
            "b[width<=1080][height>1080]/b[height<=1080]/b"
        );
        // No merge requested: unchanged.
        assert_eq!(downgrade_selector_without_ffmpeg("ba/b"), "ba/b");
        assert_eq!(downgrade_selector_without_ffmpeg("18"), "18");
    }

    #[test]
    fn args_without_ffmpeg_gate_postprocessors_and_force_player_client() {
        let mut s = JobSpec::new(
            "https://www.youtube.com/watch?v=x",
            "137+140",
            PathBuf::from("/tmp/out"),
        );
        s.audio_format = Some("mp3".into());
        s.merge_output_format = Some("mp4".into());
        s.embed_thumbnail = true;
        s.split_chapters = true;
        s.embed_subtitles = true;
        s.subtitle_format = Some("srt".into());
        s.player_client = Some("tv".into());
        // Android shape: no ffmpeg, player_client forced, no JS runtime.
        let args = s.args_for(false, true, true);
        let joined = args.join(" ");
        assert!(args.windows(2).any(|w| w == ["-f", "b"]), "{joined}");
        for gated in [
            "-x",
            "--audio-format",
            "--merge-output-format",
            "--embed-thumbnail",
            "--split-chapters",
            "--embed-subs",
            "--convert-subs",
        ] {
            assert!(!args.iter().any(|a| a == gated), "{gated} in {joined}");
        }
        // Subtitles still download as sidecar files.
        assert!(args.iter().any(|a| a == "--write-subs"), "{joined}");
        // Winning client first, fallbacks after, even with no JS runtime.
        assert!(
            args.windows(2).any(|w| w
                == [
                    "--extractor-args",
                    "youtube:player_client=tv,default,web_safari"
                ]),
            "{joined}"
        );
        assert!(!s.warnings_for(true).is_empty());
        assert!(s.warnings_for(false).is_empty());

        // With ffmpeg everything is emitted as requested.
        let args = s.args_for(false, false, false);
        let joined = args.join(" ");
        assert!(args.windows(2).any(|w| w == ["-f", "137+140"]), "{joined}");
        for flag in [
            "-x",
            "--merge-output-format",
            "--embed-thumbnail",
            "--split-chapters",
            "--embed-subs",
            "--convert-subs",
        ] {
            assert!(args.iter().any(|a| a == flag), "{flag} in {joined}");
        }
    }

    #[test]
    fn args_with_bundled_android_ffmpeg_merge_convert_embed() {
        // Android shape (forced player client) WITH the bundled
        // libffmpeg.so: merge selector survives, audio conversion
        // and subtitle embedding are emitted, and yt-dlp is pointed
        // at the jniLibs executable (it derives libffprobe.so).
        let mut s = JobSpec::new(
            "https://www.youtube.com/watch?v=x",
            "bv*[height<=1080]+ba/b[height<=1080]",
            PathBuf::from("/tmp/out"),
        );
        s.audio_format = Some("mp3".into());
        s.merge_output_format = Some("mkv".into());
        s.embed_subtitles = true;
        s.subtitle_format = Some("srt".into());
        s.ffmpeg_location = Some(PathBuf::from(
            "/data/app/com.getrix.orin/lib/arm64/libffmpeg.so",
        ));
        assert!(s.warnings_for(false).is_empty());
        let args = s.args_for(false, false, true);
        let joined = args.join(" ");
        for pair in [
            ["-f", "bv*[height<=1080]+ba/b[height<=1080]"],
            ["--audio-format", "mp3"],
            ["--merge-output-format", "mkv"],
            ["--convert-subs", "srt"],
            [
                "--ffmpeg-location",
                "/data/app/com.getrix.orin/lib/arm64/libffmpeg.so",
            ],
        ] {
            assert!(args.windows(2).any(|w| w == pair), "{pair:?} in {joined}");
        }
        assert!(args.iter().any(|a| a == "-x"), "{joined}");
        assert!(args.iter().any(|a| a == "--embed-subs"), "{joined}");
        // No sidecar subtitle download needed when embedding.
        assert!(!args.iter().any(|a| a == "--write-subs"), "{joined}");
    }

    #[test]
    fn download_args_quickjs_prefix_no_remote_ejs() {
        let mut s = JobSpec::new(
            "https://www.youtube.com/watch?v=x",
            "b",
            PathBuf::from("/tmp/out"),
        );
        s.js_runtime = Some(JsRuntime::QuickJs(PathBuf::from(
            "/data/app/com.getrix.orin/lib/arm64/libqjs.so",
        )));
        let args = s.args_for(false, true, true);
        assert!(args.windows(2).any(|w| w
            == [
                "--js-runtimes",
                "quickjs:/data/app/com.getrix.orin/lib/arm64/libqjs.so"
            ]));
        assert!(!args.iter().any(|a| a == "--remote-components"));
        // Player-client list still always present on Android shape.
        assert!(args.windows(2).any(|w| w
            == [
                "--extractor-args",
                "youtube:player_client=default,tv,web_safari"
            ]));
    }

    #[test]
    fn player_client_and_subtitle_format_validation() {
        let mut s = spec();
        s.player_client = Some("tv; rm -rf".into());
        assert!(s.validate().is_err());
        s.player_client = Some("web_safari".into());
        assert!(s.validate().is_ok());
        s.subtitle_format = Some("../../x".into());
        assert!(s.validate().is_err());
        assert_eq!(youtube_player_clients(None), "default,tv,web_safari");
        assert_eq!(youtube_player_clients(Some("tv")), "tv,default,web_safari");
    }

    #[test]
    fn note_line_never_resurrects_paused_or_terminal() {
        for stage in [Stage::Paused, Stage::Cancelled, Stage::Done, Stage::Failed] {
            let mut job = DelegateJob::new("media-1".into(), spec());
            job.stage = stage;
            job.note_line(true, "[Merger] Merging formats into \"x.mp4\"");
            assert_eq!(job.stage, stage);
            job.note_line(true, "[ExtractAudio] Destination: x.mp3");
            assert_eq!(job.stage, stage);
            job.note_line(true, "[download] Destination: /tmp/out/movie.mp4");
            assert_eq!(job.stage, stage);
        }
    }

    fn detached_job(stage: Stage) -> (DelegateJob, mpsc::Sender<i32>) {
        let mut job = DelegateJob::new("media-1".into(), spec());
        job.stage = stage;
        let (tx, rx) = mpsc::channel::<i32>();
        job.detached_done = Some(rx);
        job.writer_alive = Some(Arc::new(AtomicBool::new(true)));
        job.tail_stop = Some(Arc::new(AtomicBool::new(false)));
        (job, tx)
    }

    #[test]
    fn resume_blocked_while_detached_writer_alive() {
        let (mut job, tx) = detached_job(Stage::Paused);
        assert!(job.detached_running());
        assert!(job.is_running(), "detached writer counts as running");
        assert!(!job.snapshot().can_resume);
        assert!(job.snapshot().detached_running);
        let err = job.resume(Path::new("/nonexistent-yt-dlp")).unwrap_err();
        assert!(matches!(err, MediaError::WriterStillRunning), "{err:?}");
        // Writer exits (non-zero: partial remains): resume unblocks,
        // tail thread is told to stop, job stays Paused.
        tx.send(1).unwrap();
        job.poll();
        assert!(!job.detached_running());
        assert_eq!(job.stage, Stage::Paused);
        assert!(job.snapshot().can_resume);
        assert!(job
            .tail_stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::SeqCst)));
    }

    #[test]
    fn detached_writer_finishing_while_paused_completes_job() {
        let (mut job, tx) = detached_job(Stage::Paused);
        job.final_path = Some(PathBuf::from("/tmp/out/movie.mp4"));
        tx.send(0).unwrap();
        job.poll();
        assert_eq!(job.stage, Stage::Done);
    }

    #[test]
    fn cancel_after_detach_quarantines_orphan_output() {
        let dir = std::env::temp_dir().join(format!("getrix-orphan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("movie.mp4");
        std::fs::write(&file, b"x").unwrap();
        let (mut job, tx) = detached_job(Stage::Paused);
        job.spec.output_dir = dir.clone();
        job.final_path = Some(file.clone());
        job.cancel();
        assert_eq!(job.stage, Stage::Cancelled);
        assert!(job.detached_running(), "writer still tracked after cancel");
        tx.send(0).unwrap();
        job.poll();
        assert!(!file.exists(), "orphan must not sit as a finished file");
        assert!(dir.join("movie.mp4.cancelled-orphan").exists());
        assert!(job.final_path.is_none());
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
