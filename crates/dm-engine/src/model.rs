//! Download state model (docs/02 §5, docs/03): progress events,
//! options, and the sidecar `.part` metadata that makes resume possible.

use crate::Segment;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// Transfer state emitted to subscribers (CLI and, later, the Tauri app).
#[derive(Debug)]
pub enum State {
    /// Probing / preparing.
    Preparing,
    /// Actively downloading.
    Downloading,
    /// Paused (cancellation requested; state persisted).
    Paused,
    /// Finished and verified.
    Done,
    /// Failed with a typed error.
    Failed(crate::error::EngineError),
}

impl State {
    /// Stable string tag for logs/UI.
    pub fn tag(&self) -> &'static str {
        match self {
            State::Preparing => "preparing",
            State::Downloading => "downloading",
            State::Paused => "paused",
            State::Done => "done",
            State::Failed(_) => "failed",
        }
    }
}

/// Progress snapshot: sizes, speed (smoothed), ETA (docs/02 §5).
#[derive(Debug, Clone)]
pub struct Progress {
    /// Bytes durably written.
    pub downloaded: u64,
    /// Total bytes (None = unknown).
    pub total: Option<u64>,
    /// Smoothed download speed, bytes/sec.
    pub speed_bps: f64,
    /// Estimated seconds remaining (None when unknown or stalled).
    pub eta_secs: Option<f64>,
}

impl Progress {
    /// Fraction complete in [0, 1] when the total is known.
    pub fn fraction(&self) -> Option<f64> {
        match self.total {
            Some(0) => Some(1.0),
            Some(t) => Some((self.downloaded as f64 / t as f64).clamp(0.0, 1.0)),
            None => None,
        }
    }
}

/// Download options (docs/02 §5 defaults: 4 connections, cap 32).
/// Manual Debug below: headers/proxy may carry credentials.
#[derive(Clone)]
pub struct DownloadOptions {
    /// Parallel connections (1..=32).
    pub connections: usize,
    /// Per-download speed limit in bytes/sec; 0 = unlimited.
    pub speed_limit_bps: u64,
    /// Optional shared aggregate budget across direct downloads.
    pub global_bandwidth: Option<std::sync::Arc<crate::bandwidth::BandwidthBudget>>,
    /// Optional shared budget for all direct downloads in one queue.
    pub queue_bandwidth: Option<std::sync::Arc<crate::bandwidth::BandwidthBudget>>,
    /// Destination directory.
    pub dest_dir: PathBuf,
    /// Explicit file name override.
    pub filename: Option<String>,
    /// Overwrite an existing final file. When false, publication requires
    /// filesystem hard-link support and fails rather than replacing a file
    /// that appears during the download.
    pub overwrite: bool,
    /// Experimental: bind publication to this durable run ID. This retains
    /// proof and partial links and is not safe for production recovery yet.
    #[cfg(feature = "experimental-publication-proof")]
    pub publication_proof_id: Option<String>,
    /// Preallocate the .part file to full size.
    pub preallocate: bool,
    /// Max retries per range before the download fails.
    pub max_retries: u32,
    /// Stall timer (docs/10 §6): a connection that delivers no bytes
    /// for this long is abandoned and its range retried/replaced.
    /// Default 15s.
    pub stall_timeout: Duration,
    /// Extra request headers (Cookie, Referer, User-Agent, ...), sent on
    /// the probe and every range request. Range/If-Range are managed by
    /// the engine and always win over same-named entries here.
    pub headers: Vec<(String, String)>,
    /// Proxy URL (`http(s)://` / `socks5(h)://`, credentials allowed)
    /// applied to the probe and every range request. `None` = direct.
    /// An invalid value fails the download; it never falls back to a
    /// direct connection (that would leak the user's real IP).
    pub proxy: Option<String>,
}

impl std::fmt::Debug for DownloadOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadOptions")
            .field("connections", &self.connections)
            .field("dest_dir", &self.dest_dir)
            .field("filename", &self.filename)
            .field("headers", &format!("[{} redacted]", self.headers.len()))
            .field(
                "proxy",
                &self.proxy.as_deref().map(|p| {
                    dm_core::proxy::parse_proxy_url(p)
                        .map(|v| v.redacted())
                        .unwrap_or_else(|_| "[invalid proxy]".into())
                }),
            )
            .finish_non_exhaustive()
    }
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            connections: 4,
            speed_limit_bps: 0,
            global_bandwidth: None,
            queue_bandwidth: None,
            dest_dir: PathBuf::from("."),
            filename: None,
            overwrite: false,
            #[cfg(feature = "experimental-publication-proof")]
            publication_proof_id: None,
            preallocate: true,
            max_retries: 5,
            stall_timeout: Duration::from_secs(15),
            headers: Vec::new(),
            proxy: None,
        }
    }
}

/// Sidecar metadata persisted next to the `.part` file (docs/10 §4).
/// Written atomically (temp file + rename) so kill-9 can never leave a
/// torn file; the temp file and directory are fsynced around the
/// rename. Ranges are recorded only after their bytes are written.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sidecar {
    /// Schema version.
    pub version: u32,
    /// Original (pre-redirect) URL.
    pub url: String,
    /// Final URL after redirects.
    pub final_url: String,
    /// Total size when known.
    pub total: Option<u64>,
    /// ETag validator at start.
    pub etag: Option<String>,
    /// Last-Modified validator at start.
    pub last_modified: Option<String>,
    /// Ranges believed complete on disk.
    pub completed: Vec<Segment>,
}

impl Sidecar {
    /// Current sidecar schema version.
    pub const VERSION: u32 = 1;

    /// Creates a fresh sidecar.
    pub fn new(
        url: &str,
        final_url: &str,
        total: Option<u64>,
        etag: Option<String>,
        last_modified: Option<String>,
    ) -> Self {
        Self {
            version: Self::VERSION,
            url: url.to_owned(),
            final_url: final_url.to_owned(),
            total,
            etag,
            last_modified,
            completed: Vec::new(),
        }
    }

    /// Path of the sidecar for a `.part` file: `<name>.part.json`.
    pub fn sidecar_path(part_path: &std::path::Path) -> PathBuf {
        let mut p = part_path.as_os_str().to_owned();
        p.push(".json");
        PathBuf::from(p)
    }

    /// Loads a sidecar if present and valid. Oversized files, unknown
    /// schema versions and malformed completed ranges are treated as
    /// "no resume state" (C04/C08).
    pub fn load(part_path: &std::path::Path) -> Option<Self> {
        use std::io::Read;
        const MAX_SIDECAR_BYTES: u64 = 16 * 1024 * 1024;
        let path = Self::sidecar_path(part_path);
        if std::fs::metadata(&path).ok()?.len() > MAX_SIDECAR_BYTES {
            return None;
        }
        let mut raw = String::new();
        std::fs::File::open(&path)
            .ok()?
            .take(MAX_SIDECAR_BYTES + 1)
            .read_to_string(&mut raw)
            .ok()?;
        if raw.len() as u64 > MAX_SIDECAR_BYTES {
            return None;
        }
        let mut sidecar: Self = serde_json::from_str(&raw).ok()?;
        if sidecar.version != Self::VERSION {
            return None;
        }
        let total = sidecar.total.unwrap_or(u64::MAX);
        sidecar.completed = crate::plan::validate_completed(&sidecar.completed, total)?;
        Some(sidecar)
    }

    /// Atomically persists the sidecar: unique temp file created with
    /// `create_new` (never following a planted symlink, C07), fsynced
    /// before rename, parent directory fsynced after (C06). Credentials
    /// are stripped from persisted URLs (C28).
    pub fn save(&self, part_path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let target = Self::sidecar_path(part_path);
        let mut redacted = self.clone();
        redacted.url = crate::util::strip_url_userinfo(&self.url);
        // final_url is never fetched from the sidecar; drop its query too
        // so signed-URL tokens do not persist in the download folder.
        redacted.final_url = crate::util::redact_url(&self.final_url);
        let json = serde_json::to_string(&redacted).map_err(std::io::Error::other)?;
        // Retry a few unique temp names; create_new refuses to follow or
        // truncate anything already at the path (including symlinks).
        let mut last_err = None;
        for _ in 0..16 {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let mut tmp_os = target.as_os_str().to_owned();
            tmp_os.push(format!(".tmp-{}-{n}", std::process::id()));
            let tmp = PathBuf::from(tmp_os);
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
            }
            match opts.open(&tmp) {
                Ok(mut file) => {
                    let result = (|| -> std::io::Result<()> {
                        file.write_all(json.as_bytes())?;
                        file.sync_all()?;
                        drop(file);
                        std::fs::rename(&tmp, &target)?;
                        #[cfg(unix)]
                        if let Some(parent) = target.parent() {
                            if let Ok(dir) = std::fs::File::open(parent) {
                                let _ = dir.sync_all();
                            }
                        }
                        Ok(())
                    })();
                    if result.is_err() {
                        let _ = std::fs::remove_file(&tmp);
                    }
                    return result;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_err = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or_else(|| std::io::Error::other("sidecar temp name collision")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Segment;

    fn temp_part(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("getrix-sidecar-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("file.bin.part")
    }

    #[test]
    fn save_load_roundtrip_strips_credentials() {
        let part = temp_part("roundtrip");
        let mut sc = Sidecar::new(
            "https://user:pass@example.com/f?x=1",
            "https://cdn.example.com/f?sig=secret",
            Some(1000),
            Some("\"abc\"".into()),
            None,
        );
        sc.completed = vec![Segment::new(0, 500)];
        sc.save(&part).unwrap();
        let raw = std::fs::read_to_string(Sidecar::sidecar_path(&part)).unwrap();
        assert!(!raw.contains("pass"), "{raw}");
        assert!(!raw.contains("secret"), "{raw}");
        let loaded = Sidecar::load(&part).unwrap();
        assert_eq!(loaded.completed, vec![Segment::new(0, 500)]);
        let _ = std::fs::remove_dir_all(part.parent().unwrap());
    }

    #[test]
    fn load_rejects_wrong_version_and_inverted_ranges() {
        let part = temp_part("version");
        let mut sc = Sidecar::new("https://e/f", "https://e/f", Some(1000), None, None);
        sc.version = 999;
        std::fs::write(
            Sidecar::sidecar_path(&part),
            serde_json::to_string(&sc).unwrap(),
        )
        .unwrap();
        assert!(Sidecar::load(&part).is_none());
        sc.version = Sidecar::VERSION;
        sc.completed = vec![Segment::new(600, 500)];
        std::fs::write(
            Sidecar::sidecar_path(&part),
            serde_json::to_string(&sc).unwrap(),
        )
        .unwrap();
        assert!(Sidecar::load(&part).is_none());
        let _ = std::fs::remove_dir_all(part.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn save_does_not_follow_planted_tmp_symlink() {
        let part = temp_part("symlink");
        let victim = part.parent().unwrap().join("victim.txt");
        std::fs::write(&victim, "keep me").unwrap();
        // Old fixed temp name as a symlink to the victim.
        let mut tmp_os = Sidecar::sidecar_path(&part).into_os_string();
        tmp_os.push(".tmp");
        std::os::unix::fs::symlink(&victim, PathBuf::from(tmp_os)).unwrap();
        let sc = Sidecar::new("https://e/f", "https://e/f", Some(1), None, None);
        sc.save(&part).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        let _ = std::fs::remove_dir_all(part.parent().unwrap());
    }
}
