//! Component manager (docs/06 section 2): manages yt-dlp, Deno and
//! ffmpeg as managed external components. The tools are deliberately
//! NOT bundled in the source tree or installer: on first run the app
//! downloads the latest release of each in the background (while
//! onboarding is on screen), verifies every download against the
//! checksum published with the release, and retries on a timer until
//! all are installed. A package may optionally stage copies under
//! `resources/media-tools` (scripts/fetch-media-tools.*) for offline
//! seeding, but that is not the default distribution. The previous
//! version is kept for rollback. Layout under the app data directory:
//!
//! ```text
//! components/
//!   components.json          registry (active version per component)
//!   yt-dlp/<version>/yt-dlp  (or yt-dlp.exe)
//!   deno/<version>/deno
//!   ffmpeg/<version>/ffmpeg(.exe)
//! ```
//!
//! Update checks run at most every 12 h (persisted `last_check_at`)
//! unless forced. Stable and Nightly channels for yt-dlp.
//!
//! Flavor gate: in `play-safe` builds the network install/update
//! path (`check_updates`, `auto_update_all`, `install`,
//! `install_if_missing`, `latest_release` and the HTTP fetchers) is
//! compiled out and replaced with pinned-component stubs — yt-dlp
//! ships inside the AAB and only updates with the app. Seeding a
//! bundled copy via `install_bytes` stays available in both flavors.

use crate::error::MediaError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Update-check interval (docs/06: at most every 12 h).
pub const UPDATE_CHECK_INTERVAL_SECS: i64 = 12 * 60 * 60;
// A component archive and its selected executable are bounded independently.
const MAX_COMPONENT_DOWNLOAD: u64 = 512 * 1024 * 1024;
const MAX_COMPONENT_BINARY: u64 = 256 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 10_000;

// The process mutex also serializes independently created managers in the
// same process; the advisory file lock coordinates cooperating processes.
static COMPONENT_REGISTRY_WRITES: Mutex<()> = Mutex::new(());
const REGISTRY_LOCK_FILE: &str = ".components-registry.lock";

struct RegistryWriteGuard {
    // Drop the file lock before releasing the process-local guard. The lock
    // file itself stays in place; deleting it could split cooperating writers.
    _file: std::fs::File,
    _process: MutexGuard<'static, ()>,
}

fn registry_write_guard(root: &Path) -> Result<RegistryWriteGuard, MediaError> {
    let process = COMPONENT_REGISTRY_WRITES
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(root)
        .map_err(|e| MediaError::Io(format!("cannot create component registry directory: {e}")))?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options
        .open(root.join(REGISTRY_LOCK_FILE))
        .map_err(|e| MediaError::Io(format!("cannot open component registry lock: {e}")))?;
    let metadata = file
        .metadata()
        .map_err(|e| MediaError::Io(format!("cannot inspect component registry lock: {e}")))?;
    if !metadata.is_file() {
        return Err(MediaError::Io(
            "component registry lock is not a regular file".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(MediaError::Io(
                "component registry lock has unexpected links".into(),
            ));
        }
    }
    // Blocking lock: a cooperating writer (background bootstrap vs a
    // Settings install click) must queue, not fail after downloading.
    // Same-process writers already serialize on the process mutex
    // above, so this only waits on another process, whose registry
    // operations are short (extract + publish).
    file.lock()
        .map_err(|e| MediaError::Io(format!("cannot lock component registry: {e}")))?;
    Ok(RegistryWriteGuard {
        _file: file,
        _process: process,
    })
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version != "."
        && version != ".."
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Compare dotted version strings numerically where possible
/// (`2026.12.24` yt-dlp dates, `v2.1.0` Deno, `7.1` ffmpeg).
/// Non-numeric segments compare lexically; a leading `v` is ignored.
/// Returns None when either side has no comparable segment (the
/// ffmpeg `release` placeholder), meaning "cannot prove ordering".
pub fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    fn segments(v: &str) -> Vec<String> {
        v.trim()
            .trim_start_matches('v')
            .split(['.', '-', '_'])
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }
    let (sa, sb) = (segments(a), segments(b));
    if sa.is_empty() || sb.is_empty() {
        return None;
    }
    // A purely alphabetic placeholder ("release") proves nothing.
    if sa.iter().all(|s| s.parse::<u64>().is_err()) || sb.iter().all(|s| s.parse::<u64>().is_err())
    {
        return None;
    }
    for i in 0..sa.len().max(sb.len()) {
        let (x, y) = (
            sa.get(i).map(String::as_str).unwrap_or("0"),
            sb.get(i).map(String::as_str).unwrap_or("0"),
        );
        let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(xn), Ok(yn)) => xn.cmp(&yn),
            _ => x.cmp(y),
        };
        if ord != std::cmp::Ordering::Equal {
            return Some(ord);
        }
    }
    Some(std::cmp::Ordering::Equal)
}

/// True when `latest` is provably newer than `current` (or current
/// is absent/unorderable, e.g. first install / ffmpeg `release`).
pub fn is_newer_version(latest: &str, current: Option<&str>) -> bool {
    match current {
        None => true,
        Some(current) => match compare_versions(latest, current) {
            Some(std::cmp::Ordering::Greater) => true,
            Some(_) => false,
            None => latest != current,
        },
    }
}

fn prepare_component_binary(path: &Path) -> Result<(), MediaError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| MediaError::Io(format!("cannot set component binary permissions: {e}")))?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| MediaError::Io(format!("cannot open staged component binary: {e}")))?;
    file.sync_all()
        .map_err(|e| MediaError::Io(format!("cannot sync staged component binary: {e}")))
}

fn require_regular_component_file(path: &Path) -> Result<(), MediaError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| MediaError::Io(format!("cannot inspect previous component binary: {e}")))?;
    if !metadata.file_type().is_file() {
        return Err(MediaError::Io(
            "previous component binary is not a regular file".into(),
        ));
    }
    Ok(())
}

/// Managed external components (docs/06 section 2 table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComponentKind {
    /// yt-dlp: extraction + Delegate download.
    YtDlp,
    /// Deno: JavaScript runtime for full YouTube support.
    Deno,
    /// ffmpeg/ffprobe: merge, remux, audio extraction.
    Ffmpeg,
}

impl ComponentKind {
    /// Registry/layout name.
    pub fn name(&self) -> &'static str {
        match self {
            ComponentKind::YtDlp => "yt-dlp",
            ComponentKind::Deno => "deno",
            ComponentKind::Ffmpeg => "ffmpeg",
        }
    }

    /// Parse from the wire name (`yt-dlp` | `deno` | `ffmpeg`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "yt-dlp" => Some(ComponentKind::YtDlp),
            "deno" => Some(ComponentKind::Deno),
            "ffmpeg" => Some(ComponentKind::Ffmpeg),
            _ => None,
        }
    }

    /// All component kinds (for list/status commands).
    pub fn all() -> [ComponentKind; 3] {
        [
            ComponentKind::YtDlp,
            ComponentKind::Deno,
            ComponentKind::Ffmpeg,
        ]
    }

    /// Binary file name inside the version directory.
    pub fn binary_name(&self) -> &'static str {
        match self {
            ComponentKind::YtDlp => {
                if cfg!(windows) {
                    "yt-dlp.exe"
                } else {
                    "yt-dlp"
                }
            }
            ComponentKind::Deno => {
                if cfg!(windows) {
                    "deno.exe"
                } else {
                    "deno"
                }
            }
            ComponentKind::Ffmpeg => {
                if cfg!(windows) {
                    "ffmpeg.exe"
                } else {
                    "ffmpeg"
                }
            }
        }
    }

    /// True when the download is a raw binary (yt-dlp standalone);
    /// false when it is a zip archive (Deno, ffmpeg builds).
    fn is_raw_binary(&self) -> bool {
        matches!(self, ComponentKind::YtDlp)
    }
}

/// One installed version record (registry `versions` entry).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VersionRecord {
    /// SHA-256 of the downloaded artifact, verified at install time.
    pub sha256: String,
    /// Install time (Unix seconds).
    pub installed_at: i64,
    /// Monotonic install sequence: breaks same-second ties so
    /// rollback picks the truly previous version (C33).
    #[serde(default)]
    pub seq: u64,
}

/// Registry entry for one component (`components.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ComponentEntry {
    /// Currently active version.
    pub active: Option<String>,
    /// Channel the active version came from (`stable` | `nightly`).
    pub channel: Option<String>,
    /// Last update-check time (Unix seconds), for the 12 h gate.
    pub last_check_at: Option<i64>,
    /// All kept versions (previous versions retained for rollback).
    #[serde(default)]
    pub versions: BTreeMap<String, VersionRecord>,
}

/// Installed-component summary returned to callers/UI.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct InstalledComponent {
    /// Component name (`yt-dlp`, `deno`, `ffmpeg`).
    pub name: String,
    /// Active version, when installed.
    pub version: Option<String>,
    /// Channel of the active version.
    pub channel: Option<String>,
    /// SHA-256 recorded at install time.
    pub sha256: Option<String>,
    /// Binary path of the active version.
    pub binary_path: Option<PathBuf>,
    /// System binary found on PATH (when nothing managed is active).
    pub system_path: Option<PathBuf>,
    /// A download/install of this component is running right now
    /// (background bootstrap, auto-update, or a manual install).
    #[serde(default)]
    pub installing: bool,
    /// Why the most recent install attempt failed, if it did. The
    /// background retry clears this on the next attempt.
    #[serde(default)]
    pub install_error: Option<String>,
}

/// In-flight install bookkeeping for one component (UI state).
#[derive(Debug, Clone, Default)]
struct InstallState {
    active: usize,
    error: Option<String>,
}

// Serializes network installs process-wide: the background bootstrap,
// the auto-update pass and a manual Settings install must not download
// the same ~120 MB archive twice or race the registry publish.
#[cfg(not(feature = "play-safe"))]
static COMPONENT_INSTALLS: Mutex<()> = Mutex::new(());

/// Result of an update check for one component.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UpdateStatus {
    /// Component name.
    pub name: String,
    /// Currently active version, if any.
    pub current: Option<String>,
    /// Latest version offered by the component's channel.
    pub latest: Option<String>,
    /// Whether `latest` differs from `current`.
    pub update_available: bool,
    /// Whether a network check actually ran (false when the 12 h
    /// gate skipped it and the stored state was reused).
    pub checked: bool,
}

/// The component manager. Owns `<data_dir>/components/`.
#[derive(Debug, Clone)]
pub struct ComponentManager {
    root: PathBuf,
    install_state: Arc<Mutex<BTreeMap<String, InstallState>>>,
}

impl ComponentManager {
    /// Create a manager rooted at the `components/` directory.
    pub fn new(root: PathBuf) -> Self {
        ComponentManager {
            root,
            install_state: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    #[cfg(any(not(feature = "play-safe"), test))]
    fn mark_install_started(&self, kind: ComponentKind) {
        if let Ok(mut state) = self.install_state.lock() {
            let entry = state.entry(kind.name().into()).or_default();
            entry.active += 1;
            entry.error = None;
        }
    }

    #[cfg(any(not(feature = "play-safe"), test))]
    fn mark_install_finished(&self, kind: ComponentKind, error: Option<String>) {
        if let Ok(mut state) = self.install_state.lock() {
            let entry = state.entry(kind.name().into()).or_default();
            entry.active = entry.active.saturating_sub(1);
            if error.is_some() {
                entry.error = error;
            }
        }
    }

    fn install_state_for(&self, kind: ComponentKind) -> (bool, Option<String>) {
        self.install_state
            .lock()
            .ok()
            .and_then(|state| state.get(kind.name()).cloned())
            .map(|state| (state.active > 0, state.error))
            .unwrap_or((false, None))
    }

    /// Manager rooted at `<data_dir>/components`.
    pub fn in_data_dir(data_dir: &Path) -> Self {
        ComponentManager::new(data_dir.join("components"))
    }

    /// Root directory (`<data_dir>/components`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn registry_path(&self) -> PathBuf {
        self.root.join("components.json")
    }

    // Only a genuinely absent registry represents a first installation. Read
    // and parse failures must not be converted to an empty registry by a
    // mutating operation, or existing component metadata could be overwritten.
    fn load_checked(&self) -> Result<BTreeMap<String, ComponentEntry>, MediaError> {
        let path = self.registry_path();
        // Bounded registry read (C33): a corrupt/planted huge file
        // must not OOM the app on every status check.
        const MAX_REGISTRY_BYTES: u64 = 1024 * 1024;
        let read_result = (|| -> std::io::Result<String> {
            let file = std::fs::File::open(&path)?;
            let mut bytes = Vec::new();
            std::io::Read::take(&file, MAX_REGISTRY_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_REGISTRY_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "component registry exceeds size limit",
                ));
            }
            String::from_utf8(bytes)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
        })();
        match read_result {
            Ok(text) => {
                let registry: BTreeMap<String, ComponentEntry> = serde_json::from_str(&text)
                    .map_err(|e| MediaError::Io(format!("invalid component registry: {e}")))?;
                if registry.len() > 16 {
                    return Err(MediaError::Io(
                        "component registry has too many entries".into(),
                    ));
                }
                for entry in registry.values() {
                    if entry.versions.len() > 64
                        || entry.versions.keys().any(|version| !valid_version(version))
                        || entry.versions.values().any(|record| {
                            record.sha256.len() != 64
                                || !record.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                        || entry.active.as_ref().is_some_and(|version| {
                            !valid_version(version) || !entry.versions.contains_key(version)
                        })
                    {
                        return Err(MediaError::Io(
                            "invalid component registry version records".into(),
                        ));
                    }
                }
                Ok(registry)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(&path) {
                    Err(metadata_error)
                        if metadata_error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        Ok(BTreeMap::new())
                    }
                    Ok(_) => Err(MediaError::Io(
                        "component registry exists but could not be read".into(),
                    )),
                    Err(metadata_error) => Err(MediaError::Io(format!(
                        "cannot inspect component registry: {metadata_error}"
                    ))),
                }
            }
            Err(e) => Err(MediaError::Io(format!(
                "cannot read component registry: {e}"
            ))),
        }
    }

    // Legacy binary resolution returns an Option; mutating operations and the
    // API status endpoint use the checked variant instead.
    fn load(&self) -> BTreeMap<String, ComponentEntry> {
        self.load_checked().unwrap_or_default()
    }

    // Fail before publishing a new version if evidence of an interrupted
    // registry write is already present. The exclusive create in `save` is
    // still required to close races between this check and publication.
    /// Observe the registry staging path without modifying it. The result is
    /// an instantaneous observation, not proof that no writer is active.
    pub fn registry_staging_present(&self) -> Result<bool, MediaError> {
        match std::fs::symlink_metadata(self.root.join("components.json.tmp")) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(MediaError::Io(format!(
                "cannot inspect component registry staging file: {e}"
            ))),
        }
    }

    /// Observe possible component staging paths without opening, modifying or
    /// classifying them. The bounded listing can be incomplete and may race
    /// with active writers; no path is established as safe to remove.
    pub fn observe_component_staging_paths(&self) -> Result<(Vec<PathBuf>, bool), MediaError> {
        const MAX_EXAMINED: usize = 4096;
        const MAX_REPORTED: usize = 32;
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return match std::fs::symlink_metadata(&self.root) {
                    Err(metadata_error)
                        if metadata_error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        Ok((Vec::new(), false))
                    }
                    Ok(_) => Err(MediaError::Io(
                        "component directory exists but cannot be read".into(),
                    )),
                    Err(metadata_error) => Err(MediaError::Io(format!(
                        "cannot inspect component directory: {metadata_error}"
                    ))),
                };
            }
            Err(error) => {
                return Err(MediaError::Io(format!(
                    "cannot read component directory: {error}"
                )))
            }
        };
        let mut found = Vec::new();
        let mut incomplete = false;
        for (examined, entry) in entries.enumerate() {
            if examined == MAX_EXAMINED {
                incomplete = true;
                break;
            }
            let entry = entry.map_err(|e| {
                MediaError::Io(format!("cannot inspect component directory entry: {e}"))
            })?;
            if entry.file_name().to_string_lossy().starts_with(".staging-") {
                if found.len() == MAX_REPORTED {
                    incomplete = true;
                    break;
                }
                found.push(entry.path());
            }
        }
        found.sort();
        Ok((found, incomplete))
    }

    /// Observe paths directly under known component directories that are not
    /// recorded in the current readable registry. This bounded, non-atomic
    /// scan does not establish ownership or whether a path is safe to remove.
    pub fn observe_unregistered_component_paths(&self) -> Result<(Vec<PathBuf>, bool), MediaError> {
        const MAX_EXAMINED: usize = 4096;
        const MAX_REPORTED: usize = 32;
        let registry = self.load_checked()?;
        let mut found = Vec::new();
        let mut examined = 0usize;
        let mut incomplete = false;
        'components: for kind in ComponentKind::all() {
            let base = self.root.join(kind.name());
            match std::fs::symlink_metadata(&base) {
                Ok(metadata) if metadata.file_type().is_dir() => {}
                Ok(_) => {
                    return Err(MediaError::Io(format!(
                        "component directory {} is not a directory",
                        kind.name()
                    )))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(MediaError::Io(format!(
                        "cannot inspect component directory: {error}"
                    )))
                }
            }
            let entries = std::fs::read_dir(&base).map_err(|error| {
                MediaError::Io(format!("cannot read component directory: {error}"))
            })?;
            let recorded = registry.get(kind.name());
            for entry in entries {
                if examined == MAX_EXAMINED {
                    incomplete = true;
                    break 'components;
                }
                examined += 1;
                let entry = entry.map_err(|error| {
                    MediaError::Io(format!("cannot inspect component path: {error}"))
                })?;
                let name = entry.file_name();
                let is_recorded = name.to_str().is_some_and(|name| {
                    recorded.is_some_and(|item| item.versions.contains_key(name))
                });
                if !is_recorded {
                    if found.len() == MAX_REPORTED {
                        incomplete = true;
                        break 'components;
                    }
                    found.push(entry.path());
                }
            }
        }
        found.sort();
        Ok((found, incomplete))
    }

    fn ensure_registry_staging_available(&self) -> Result<(), MediaError> {
        // A fresh staging file blocks; a stale (>1 h) one is recovered
        // in `save` under the write lock (C33).
        let tmp = self.root.join("components.json.tmp");
        match std::fs::symlink_metadata(&tmp) {
            Ok(metadata) => {
                let stale = metadata
                    .modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > std::time::Duration::from_secs(3600));
                if stale {
                    Ok(())
                } else {
                    Err(MediaError::Io("component registry staging file already exists; inspect it before retrying".into()))
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(MediaError::Io(format!(
                "cannot inspect component registry staging file: {e}"
            ))),
        }
    }

    fn save(&self, registry: &BTreeMap<String, ComponentEntry>) -> Result<(), MediaError> {
        std::fs::create_dir_all(&self.root).map_err(|e| MediaError::Io(e.to_string()))?;
        let text =
            serde_json::to_string_pretty(registry).map_err(|e| MediaError::Io(e.to_string()))?;
        // Never truncate an existing staging file: it could belong to another
        // writer or be evidence of an interrupted operation. A staging
        // file older than an hour, observed while holding the registry
        // write lock, is leftover from a crashed writer and is removed
        // so installs are not wedged forever (C33).
        let tmp = self.root.join("components.json.tmp");
        if let Ok(metadata) = std::fs::symlink_metadata(&tmp) {
            let stale = metadata
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(3600));
            if stale && metadata.file_type().is_file() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| {
                MediaError::Io(format!(
                    "cannot reserve component registry staging file: {e}"
                ))
            })?;
        if let Err(error) = file
            .write_all(text.as_bytes())
            .and_then(|_| file.sync_all())
        {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(MediaError::Io(format!(
                "cannot write component registry: {error}"
            )));
        }
        drop(file);
        if let Err(error) = std::fs::rename(&tmp, self.registry_path()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(MediaError::Io(format!(
                "cannot publish component registry: {error}"
            )));
        }
        // Persist the rename itself (C33).
        #[cfg(unix)]
        if let Ok(dir) = std::fs::File::open(&self.root) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    /// Directory holding one installed version.
    pub fn version_dir(&self, kind: ComponentKind, version: &str) -> PathBuf {
        self.root.join(kind.name()).join(version)
    }

    /// Active version record for a component, if installed.
    pub fn installed(&self, kind: ComponentKind) -> Option<InstalledComponent> {
        self.installed_from_registry(kind, &self.load())
    }

    fn installed_from_registry(
        &self,
        kind: ComponentKind,
        registry: &BTreeMap<String, ComponentEntry>,
    ) -> Option<InstalledComponent> {
        let entry = registry.get(kind.name())?;
        let version = entry.active.clone()?;
        let record = entry.versions.get(&version)?;
        let binary = self.version_dir(kind, &version).join(kind.binary_name());
        Some(InstalledComponent {
            name: kind.name().into(),
            version: Some(version),
            channel: entry.channel.clone(),
            sha256: Some(record.sha256.clone()),
            // A corrupt/non-executable managed binary must not shadow
            // a working system copy (C11).
            binary_path: if is_executable_file(&binary) {
                Some(binary)
            } else {
                None
            },
            system_path: None,
            installing: self.install_state_for(kind).0,
            install_error: self.install_state_for(kind).1,
        })
    }

    /// Status for every component (installed or not), failing on registry errors.
    pub fn list_all_checked(&self) -> Result<Vec<InstalledComponent>, MediaError> {
        let registry = self.load_checked()?;
        Ok(ComponentKind::all()
            .into_iter()
            .map(|kind| match self.installed_from_registry(kind, &registry) {
                Some(mut info) => {
                    if info.binary_path.is_none() {
                        info.system_path = self.detect_system(kind);
                    }
                    info
                }
                None => InstalledComponent {
                    name: kind.name().into(),
                    version: None,
                    channel: None,
                    sha256: None,
                    binary_path: None,
                    system_path: self.detect_system(kind),
                    installing: self.install_state_for(kind).0,
                    install_error: self.install_state_for(kind).1,
                },
            })
            .collect())
    }

    /// Legacy status interface. New callers should use `list_all_checked`.
    pub fn list_all(&self) -> Vec<InstalledComponent> {
        self.list_all_checked().unwrap_or_else(|_| {
            ComponentKind::all()
                .into_iter()
                .map(|kind| InstalledComponent {
                    name: kind.name().into(),
                    version: None,
                    channel: None,
                    sha256: None,
                    binary_path: None,
                    system_path: self.detect_system(kind),
                    installing: self.install_state_for(kind).0,
                    install_error: self.install_state_for(kind).1,
                })
                .collect()
        })
    }

    /// Path to the active managed binary, when installed and present.
    pub fn binary_path(&self, kind: ComponentKind) -> Option<PathBuf> {
        self.installed(kind).and_then(|info| info.binary_path)
    }

    /// Find a system binary on PATH (user-installed yt-dlp/deno/ffmpeg).
    pub fn detect_system(&self, kind: ComponentKind) -> Option<PathBuf> {
        let name = kind.binary_name();
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            // Skip empty/relative PATH entries (C11): they resolve
            // against the process cwd, where a planted binary in a
            // downloaded folder would be executed.
            if dir.as_os_str().is_empty() || !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Managed binary first, then system PATH (docs/06: point yt-dlp
    /// at the managed runtime; detect the user's otherwise).
    pub fn resolve_binary(&self, kind: ComponentKind) -> Option<PathBuf> {
        self.binary_path(kind).or_else(|| self.detect_system(kind))
    }

    /// Check for a newer version. Unless `force`, at most one network
    /// check per 12 h per component (persisted `last_check_at`).
    #[cfg(not(feature = "play-safe"))]
    pub fn check_updates(
        &self,
        kind: ComponentKind,
        channel: &str,
        force: bool,
    ) -> Result<UpdateStatus, MediaError> {
        {
            let _guard = registry_write_guard(&self.root)?;
            let registry = self.load_checked()?;
            if let Some(entry) = registry.get(kind.name()) {
                // A channel switch always re-checks (C10): the 12 h
                // gate must not hide the other channel's releases.
                let same_channel = entry.channel.as_deref() == Some(channel);
                let fresh = same_channel
                    && entry
                        .last_check_at
                        .map(|t| now_unix().saturating_sub(t) < UPDATE_CHECK_INTERVAL_SECS)
                        .unwrap_or(false);
                if fresh && !force {
                    return Ok(UpdateStatus {
                        name: kind.name().into(),
                        update_available: false,
                        current: entry.active.clone(),
                        latest: None,
                        checked: false,
                    });
                }
            }
        }
        // Network work does not hold the write lock. Re-read once it finishes
        // so an install or rollback during the request is not overwritten.
        let (latest, _, _, _) = self.latest_release(kind, channel)?;
        let _guard = registry_write_guard(&self.root)?;
        let mut registry = self.load_checked()?;
        let entry = registry.entry(kind.name().into()).or_default();
        let current = entry.active.clone();
        entry.last_check_at = Some(now_unix());
        self.save(&registry)?;
        Ok(UpdateStatus {
            name: kind.name().into(),
            // A downgrade is never an "update" (Medium-26): a
            // compromised/rolled-back publisher response must not
            // silently replace a newer managed binary.
            update_available: is_newer_version(&latest, current.as_deref()),
            current,
            latest: Some(latest),
            checked: true,
        })
    }

    /// Background auto-update: for every component with a managed
    /// version installed, check the publisher (throttled to once per
    /// 12 h per component by `check_updates`) and install the latest
    /// release when it differs. A failure on one component never fails
    /// the pass. Returns the names updated in this pass.
    ///
    /// Only managed installs are touched — system copies on PATH stay
    /// the user's responsibility (same rule as `components_check`).
    #[cfg(not(feature = "play-safe"))]
    pub fn auto_update_all(&self) -> Vec<String> {
        let items = match self.list_all_checked() {
            Ok(items) => items,
            Err(e) => {
                eprintln!("getrix: auto-update skipped, registry unreadable: {e}");
                return Vec::new();
            }
        };
        let mut updated = Vec::new();
        for item in items {
            if item.version.is_none() {
                continue; // never installed as a managed component
            }
            let Some(kind) = ComponentKind::from_name(&item.name) else {
                continue;
            };
            let channel = item.channel.as_deref().unwrap_or("stable");
            let status = match self.check_updates(kind, channel, false) {
                Ok(status) => status,
                // ffmpeg has no remote update channel outside Windows
                // in v1: skip instead of failing the whole pass.
                Err(MediaError::InvalidSpec(_))
                    if kind == ComponentKind::Ffmpeg && !cfg!(windows) =>
                {
                    continue;
                }
                Err(e) => {
                    eprintln!("getrix: auto-update check for {} failed: {e}", item.name);
                    continue;
                }
            };
            if !status.update_available {
                continue;
            }
            match self.install(kind, channel) {
                Ok(_) => {
                    eprintln!(
                        "getrix: auto-updated {} to {}",
                        item.name,
                        status.latest.as_deref().unwrap_or("latest")
                    );
                    updated.push(item.name);
                }
                Err(e) => {
                    eprintln!("getrix: auto-update install for {} failed: {e}", item.name);
                }
            }
        }
        updated
    }

    /// Install the latest release of a component from the given
    /// channel (`stable` | `nightly`; nightly is yt-dlp-only).
    /// Verifies the published checksum before touching the registry;
    /// on any failure the previously active version stays active.
    #[cfg(not(feature = "play-safe"))]
    pub fn install(
        &self,
        kind: ComponentKind,
        channel: &str,
    ) -> Result<InstalledComponent, MediaError> {
        self.install_inner(kind, channel, false)
    }

    /// Like [`Self::install`], but a no-op when a managed binary is
    /// already present by the time the install slot is acquired. The
    /// background bootstrap uses this so the startup thread and the
    /// retry thread cannot both download the same component.
    #[cfg(not(feature = "play-safe"))]
    pub fn install_if_missing(
        &self,
        kind: ComponentKind,
        channel: &str,
    ) -> Result<InstalledComponent, MediaError> {
        self.install_inner(kind, channel, true)
    }

    #[cfg(not(feature = "play-safe"))]
    fn install_inner(
        &self,
        kind: ComponentKind,
        channel: &str,
        only_if_missing: bool,
    ) -> Result<InstalledComponent, MediaError> {
        self.mark_install_started(kind);
        let result = (|| {
            let _slot = COMPONENT_INSTALLS
                .lock()
                .map_err(|_| MediaError::Io("component install lock is unavailable".into()))?;
            if only_if_missing {
                if let Some(info) = self.installed(kind) {
                    if info.binary_path.is_some() {
                        return Ok(info);
                    }
                }
            }
            self.load_checked()?;
            let (version, asset, download_url, checksum_url) =
                self.latest_release(kind, channel)?;
            // Refuse downgrades on the network install path (explicit
            // rollback to an already-installed version is separate).
            // Same-version reinstall stays allowed as a repair.
            if let Some(current) = self.installed(kind).and_then(|i| i.version) {
                if compare_versions(&version, &current) == Some(std::cmp::Ordering::Less) {
                    return Err(MediaError::InvalidSpec(format!(
                        "{} {version} is older than the installed {current}; refusing to downgrade",
                        kind.name()
                    )));
                }
            }
            let bytes = http_get_bytes(&download_url)?;
            let checksum_text = http_get_text(&checksum_url)?;
            let expected = parse_checksum(&checksum_text, &asset)
                .ok_or_else(|| MediaError::Corrupt(format!("no checksum for {asset}")))?;
            self.install_bytes(kind, &version, &bytes, &expected, channel)?;
            self.installed(kind)
                .ok_or_else(|| MediaError::Io("install did not register".into()))
        })();
        self.mark_install_finished(kind, result.as_ref().err().map(|e| e.to_string()));
        result
    }

    /// Play-safe stub: components are pinned in the app bundle; there
    /// is no update check to run. Reports the installed version with
    /// `checked: false` so callers show "up to date" honestly.
    #[cfg(feature = "play-safe")]
    pub fn check_updates(
        &self,
        kind: ComponentKind,
        _channel: &str,
        _force: bool,
    ) -> Result<UpdateStatus, MediaError> {
        Ok(UpdateStatus {
            name: kind.name().into(),
            update_available: false,
            current: self.installed(kind).and_then(|info| info.version),
            latest: None,
            checked: false,
        })
    }

    /// Play-safe stub: no self-update path exists in this flavor.
    #[cfg(feature = "play-safe")]
    pub fn auto_update_all(&self) -> Vec<String> {
        Vec::new()
    }

    /// Play-safe stub: network installs are compiled out; the pinned
    /// bundled copy (seeded via `install_bytes`) is the only source.
    #[cfg(feature = "play-safe")]
    pub fn install(
        &self,
        kind: ComponentKind,
        _channel: &str,
    ) -> Result<InstalledComponent, MediaError> {
        Err(MediaError::InvalidSpec(format!(
            "{} is bundled with this build and cannot be downloaded or updated in-app",
            kind.name()
        )))
    }

    /// Play-safe: a bundled/seeded copy satisfies this; a missing one
    /// is an honest error, never a network fetch.
    #[cfg(feature = "play-safe")]
    pub fn install_if_missing(
        &self,
        kind: ComponentKind,
        channel: &str,
    ) -> Result<InstalledComponent, MediaError> {
        if let Some(info) = self.installed(kind) {
            if info.binary_path.is_some() {
                return Ok(info);
            }
        }
        self.install(kind, channel)
    }

    /// Play-safe stub: no release coordinates are ever resolved.
    #[cfg(feature = "play-safe")]
    pub fn latest_release(
        &self,
        kind: ComponentKind,
        _channel: &str,
    ) -> Result<(String, String, String, String), MediaError> {
        Err(MediaError::InvalidSpec(format!(
            "{} is bundled with this build and cannot be downloaded or updated in-app",
            kind.name()
        )))
    }

    /// Verify the checksum and stage the selected executable, then reserve a
    /// new version directory without replacing an existing path. A registry
    /// failure can leave the newly created version directory unreferenced.
    pub fn install_bytes(
        &self,
        kind: ComponentKind,
        version: &str,
        data: &[u8],
        expected_sha256: &str,
        channel: &str,
    ) -> Result<(), MediaError> {
        if !valid_version(version) {
            return Err(MediaError::Corrupt("invalid component version".into()));
        }
        if data.len() as u64 > MAX_COMPONENT_DOWNLOAD
            || (kind.is_raw_binary() && data.len() as u64 > MAX_COMPONENT_BINARY)
        {
            return Err(MediaError::Corrupt("component exceeds size limit".into()));
        }
        let actual = sha256_hex(data);
        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err(MediaError::ChecksumMismatch {
                expected: expected_sha256.to_lowercase(),
                actual,
            });
        }

        // Serialize the registry read/modify/write with cooperating writers.
        let _guard = registry_write_guard(&self.root)?;
        let mut registry = self.load_checked()?;
        self.ensure_registry_staging_available()?;
        std::fs::create_dir_all(self.root.join(kind.name()))
            .map_err(|e| MediaError::Io(e.to_string()))?;
        // We hold the registry write lock, so no cooperating writer can
        // own a staging/replaced directory: any present are leftovers
        // of an interrupted install and are removed instead of piling
        // up (a killed 120 MB ffmpeg extract leaves a full binary).
        if let Ok(entries) = std::fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if (name.starts_with(".staging-") || name.starts_with(".replaced-"))
                    && entry
                        .path()
                        .symlink_metadata()
                        .is_ok_and(|m| m.file_type().is_dir())
                {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        let staging = self.root.join(format!(
            ".staging-{}-{}-{}",
            kind.name(),
            version,
            std::process::id()
        ));
        // Never clear a pre-existing staging path: another operation may own it.
        std::fs::create_dir(&staging).map_err(|e| {
            MediaError::Io(format!("cannot reserve component staging directory: {e}"))
        })?;

        // ffprobe ships in the same ffmpeg archive and yt-dlp looks
        // for it next to ffmpeg; extract it alongside when present.
        let companion: Option<&str> = match kind {
            ComponentKind::Ffmpeg => Some(if cfg!(windows) {
                "ffprobe.exe"
            } else {
                "ffprobe"
            }),
            _ => None,
        };
        let extract = |staging: &Path| -> Result<(), MediaError> {
            if kind.is_raw_binary() {
                let dest = staging.join(kind.binary_name());
                std::fs::write(&dest, data).map_err(|e| MediaError::Io(e.to_string()))?;
                Ok(())
            } else {
                let bytes = extract_zip_binary(data, kind.binary_name())?;
                std::fs::write(staging.join(kind.binary_name()), bytes)
                    .map_err(|e| MediaError::Io(e.to_string()))?;
                if let Some(companion) = companion {
                    if let Ok(bytes) = extract_zip_binary(data, companion) {
                        std::fs::write(staging.join(companion), bytes)
                            .map_err(|e| MediaError::Io(e.to_string()))?;
                    }
                }
                Ok(())
            }
        };
        if let Err(e) = extract(&staging) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
        if let Err(error) = prepare_component_binary(&staging.join(kind.binary_name())) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
        if let Some(companion) = companion {
            let staged = staging.join(companion);
            if staged.exists() {
                let _ = prepare_component_binary(&staged);
            }
        }

        let dest_dir = self.version_dir(kind, version);
        // Reserve the version path exclusively. If it already exists
        // (same-version reinstall/repair, e.g. ffmpeg's constant
        // "release" version, C10), swap it aside only when it is a
        // real directory — never a symlink or regular file — and
        // restore it if publishing the replacement fails.
        let mut replaced_dir: Option<PathBuf> = None;
        if let Err(error) = std::fs::create_dir(&dest_dir) {
            let is_real_dir = std::fs::symlink_metadata(&dest_dir)
                .map(|m| m.file_type().is_dir())
                .unwrap_or(false);
            if !is_real_dir {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(MediaError::Io(format!(
                    "cannot reserve component version directory: {error}"
                )));
            }
            let aside = self.root.join(format!(
                ".replaced-{}-{}-{}",
                kind.name(),
                version,
                std::process::id()
            ));
            if std::fs::rename(&dest_dir, &aside).is_err()
                || std::fs::create_dir(&dest_dir).is_err()
            {
                let _ = std::fs::rename(&aside, &dest_dir);
                let _ = std::fs::remove_dir_all(&staging);
                return Err(MediaError::Io(
                    "cannot replace existing component version directory".into(),
                ));
            }
            replaced_dir = Some(aside);
        }
        if let Err(error) = std::fs::rename(
            staging.join(kind.binary_name()),
            dest_dir.join(kind.binary_name()),
        ) {
            let _ = std::fs::remove_dir(&dest_dir);
            if let Some(aside) = &replaced_dir {
                let _ = std::fs::rename(aside, &dest_dir);
            }
            let _ = std::fs::remove_dir_all(&staging);
            return Err(MediaError::Io(format!(
                "cannot publish component binary: {error}"
            )));
        }
        if let Some(companion) = companion {
            let staged = staging.join(companion);
            if staged.exists() {
                let _ = std::fs::rename(&staged, dest_dir.join(companion));
            }
        }
        let _ = std::fs::remove_dir(&staging);
        if let Some(aside) = &replaced_dir {
            let _ = std::fs::remove_dir_all(aside);
        }

        let entry = registry.entry(kind.name().into()).or_default();
        let seq = entry.versions.values().map(|r| r.seq).max().unwrap_or(0) + 1;
        entry.versions.insert(
            version.into(),
            VersionRecord {
                sha256: actual,
                installed_at: now_unix(),
                seq,
            },
        );
        entry.active = Some(version.into());
        entry.channel = Some(channel.into());
        self.save(&registry)?;
        Ok(())
    }

    /// Roll back to the most recently installed previous version.
    /// Returns the version now active.
    pub fn rollback(&self, kind: ComponentKind) -> Result<String, MediaError> {
        let _guard = registry_write_guard(&self.root)?;
        let mut registry = self.load_checked()?;
        let entry = registry.entry(kind.name().into()).or_default();
        let current = entry.active.clone();
        let previous = entry
            .versions
            .iter()
            .filter(|(v, _)| Some(*v) != current.as_ref())
            .max_by_key(|(_, rec)| (rec.installed_at, rec.seq))
            .map(|(v, _)| v.clone());
        let version = previous.ok_or_else(|| {
            MediaError::InvalidSpec(format!(
                "no previous {} version to roll back to",
                kind.name()
            ))
        })?;
        if !valid_version(&version) {
            return Err(MediaError::Io(
                "previous component version is invalid".into(),
            ));
        }
        let binary = self.version_dir(kind, &version).join(kind.binary_name());
        require_regular_component_file(&binary)?;
        if !is_executable_file(&binary) {
            return Err(MediaError::Io(
                "previous component binary is not executable".into(),
            ));
        }
        // For raw-binary components the recorded SHA-256 is the
        // binary's own hash: verify before activating a possibly
        // tampered rollback target (C33). Zip components record the
        // archive hash, which cannot verify the extracted binary.
        if kind.is_raw_binary() {
            if let Some(record) = entry.versions.get(&version) {
                let bytes = std::fs::read(&binary)
                    .map_err(|e| MediaError::Io(format!("cannot read previous binary: {e}")))?;
                if !sha256_hex(&bytes).eq_ignore_ascii_case(&record.sha256) {
                    return Err(MediaError::ChecksumMismatch {
                        expected: record.sha256.clone(),
                        actual: sha256_hex(&bytes),
                    });
                }
            }
        }
        entry.active = Some(version.clone());
        self.save(&registry)?;
        Ok(version)
    }

    /// Latest release coordinates: (version, asset name, download URL,
    /// checksum URL). Network-only; pure parsers are unit-tested.
    #[cfg(not(feature = "play-safe"))]
    pub fn latest_release(
        &self,
        kind: ComponentKind,
        channel: &str,
    ) -> Result<(String, String, String, String), MediaError> {
        match kind {
            ComponentKind::YtDlp => {
                let repo = match channel {
                    "nightly" => "yt-dlp/yt-dlp-nightly-builds",
                    "stable" => "yt-dlp/yt-dlp",
                    other => {
                        return Err(MediaError::InvalidSpec(format!(
                            "unknown yt-dlp channel {other}"
                        )))
                    }
                };
                let asset = ytdlp_asset_name();
                let probe_url =
                    format!("https://github.com/{repo}/releases/latest/download/{asset}");
                // Follow at most ONE redirect: the first hop is
                // `.../releases/download/<tag>/<asset>` (tag recoverable);
                // following further lands on a signed
                // release-assets.githubusercontent.com URL with no tag.
                let hop_url = http_get_redirect_hop(&probe_url).ok();
                let version = hop_url
                    .as_deref()
                    .and_then(parse_release_tag)
                    .or_else(|| github_latest_tag(repo).ok())
                    .filter(|v| valid_version(v))
                    .ok_or_else(|| {
                        MediaError::Http(format!("could not read the latest {repo} release tag"))
                    })?;
                Ok((
                    version.clone(),
                    asset.to_string(),
                    // Pin the download to the probed tag: fetching
                    // `releases/latest/download` again could return a
                    // newer release than the checksum file below if
                    // one publishes between the two requests.
                    format!("https://github.com/{repo}/releases/download/{version}/{asset}"),
                    format!("https://github.com/{repo}/releases/download/{version}/SHA2-256SUMS"),
                ))
            }
            ComponentKind::Deno => {
                // dl.deno.land moved latest.txt → release-latest.txt (the
                // old path 404s, which broke online Deno installs).
                let version = http_get_text("https://dl.deno.land/release-latest.txt")?
                    .trim()
                    .to_string();
                // Validate before interpolating into URLs (S7): a
                // `../` version must not redirect the fetch.
                if !valid_version(&version) {
                    return Err(MediaError::Http("invalid Deno latest version".into()));
                }
                let asset = format!("deno-{}.zip", deno_target()?);
                Ok((
                    version.clone(),
                    asset.clone(),
                    format!("https://dl.deno.land/release/{version}/{asset}"),
                    format!("https://dl.deno.land/release/{version}/{asset}.sha256sum"),
                ))
            }
            ComponentKind::Ffmpeg => {
                // v1: vetted Windows essentials zip (gyan.dev). Linux/macOS
                // use a system ffmpeg (detect_system) — remote install
                // there needs per-platform archive handling (deferred).
                if !cfg!(windows) {
                    return Err(MediaError::InvalidSpec(
                        "ffmpeg remote install is Windows-only in v1; install ffmpeg via your package manager"
                            .into(),
                    ));
                }
                // The release-essentials URL 303-redirects to a
                // versioned package (ffmpeg-<ver>-essentials_build.zip).
                // Recovering <ver> makes update checks real: the old
                // constant "release" version compared equal forever,
                // so ffmpeg never auto-updated. Pin download+checksum
                // to that package so a new build publishing mid-install
                // cannot cause a checksum mismatch. Any probe failure
                // falls back to the unversioned URLs.
                let hop = http_get_redirect_hop(
                    "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip",
                )
                .ok()
                .filter(|url| {
                    url.starts_with("https://www.gyan.dev/") || url.starts_with("https://gyan.dev/")
                });
                if let Some(hop) = hop {
                    if let Some(version) = parse_ffmpeg_version(&hop) {
                        return Ok((
                            version,
                            "ffmpeg-release-essentials.zip".into(),
                            hop.clone(),
                            format!("{hop}.sha256"),
                        ));
                    }
                }
                Ok((
                    "release".into(),
                    "ffmpeg-release-essentials.zip".into(),
                    "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip".into(),
                    "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip.sha256"
                        .into(),
                ))
            }
        }
    }
}

/// Regular file with an executable bit (Unix) / existing file
/// (Windows, where the `.exe` name is the executability signal).
fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Current Unix time in seconds.
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// SHA-256 hex digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Find the checksum for `asset` in a published checksum file
/// (`<hex>  <name>` lines, SHA2-256SUMS / .sha256sum formats).
pub fn parse_checksum(text: &str, asset: &str) -> Option<String> {
    let is_hash = |token: &str| token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit());
    let mut lone_hash: Option<String> = None;
    let mut hash_lines = 0usize;
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        // Exact filename field match (S7): `yt-dlp_linux` must not
        // select the `yt-dlp_linux_aarch64` checksum.
        let names_asset = tokens.iter().any(|t| {
            let name = t.trim_matches('*');
            name == asset || name.rsplit('/').next().is_some_and(|base| base == asset)
        });
        if let Some(hash) = tokens.iter().find(|t| is_hash(t.trim_matches('*'))) {
            hash_lines += 1;
            if names_asset {
                return Some(hash.trim_matches('*').to_lowercase());
            }
            if tokens.len() == 1 {
                lone_hash = Some(hash.trim_matches('*').to_lowercase());
            }
        }
    }
    // Single-asset checksum files (e.g. gyan.dev .sha256) contain a
    // bare hash with no filename.
    if hash_lines == 1 {
        lone_hash
    } else {
        None
    }
}

/// Extract `version` from a GitHub release URL (`.../releases/tag/<v>/...`).
pub fn parse_release_tag(url: &str) -> Option<String> {
    // Release page: `.../releases/tag/<tag>`.
    let after = url
        .split("/tag/")
        .nth(1)
        // Direct asset hop: `.../releases/download/<tag>/<asset>`.
        .or_else(|| url.split("/releases/download/").nth(1))?;
    let version = after.split('/').next()?;
    if version.is_empty() {
        None
    } else {
        Some(version.to_string())
    }
}

/// Extract the ffmpeg version from a gyan.dev package URL
/// (`.../ffmpeg-9.1-essentials_build.zip` -> `9.1`).
pub fn parse_ffmpeg_version(url: &str) -> Option<String> {
    let file = url.rsplit('/').next()?;
    let version = file
        .strip_prefix("ffmpeg-")?
        .strip_suffix("-essentials_build.zip")?;
    valid_version(version).then(|| version.to_string())
}

/// yt-dlp standalone asset name for this platform.
#[cfg(not(feature = "play-safe"))]
fn ytdlp_asset_name() -> &'static str {
    if cfg!(windows) {
        "yt-dlp.exe"
    } else if cfg!(target_os = "macos") {
        "yt-dlp_macos"
    } else {
        "yt-dlp_linux"
    }
}

/// Deno release target triple for this platform.
#[cfg(not(feature = "play-safe"))]
fn deno_target() -> Result<&'static str, MediaError> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-gnu"),
        ("macos", "x86_64") => Ok("x86_64-apple-darwin"),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("windows", "x86_64") => Ok("x86_64-pc-windows-msvc"),
        (os, arch) => Err(MediaError::InvalidSpec(format!(
            "unsupported platform for Deno: {os}/{arch}"
        ))),
    }
}

/// Extract the named binary from a zip archive: exact root entry
/// (Deno) or any `*/<name>` entry (ffmpeg build trees).
fn extract_zip_binary(data: &[u8], binary_name: &str) -> Result<Vec<u8>, MediaError> {
    extract_zip_binary_with_limit(data, binary_name, MAX_COMPONENT_BINARY)
}

fn extract_zip_binary_with_limit(
    data: &[u8],
    binary_name: &str,
    limit: u64,
) -> Result<Vec<u8>, MediaError> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(data)).map_err(|e| MediaError::Corrupt(e.to_string()))?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(MediaError::Corrupt("too many archive entries".into()));
    }
    let suffix = format!("/{binary_name}");
    let mut selected = None;
    // Validate *every* central-directory entry before consuming any data.
    // No archive path is ever used as a filesystem destination.
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| MediaError::Corrupt(e.to_string()))?;
        let name = file
            .name()
            .map_err(|e| MediaError::Corrupt(e.to_string()))?
            .replace('\\', "/");
        if name.starts_with('/')
            || name.contains(':')
            || name.contains('\0')
            || name.split('/').any(|part| part == ".." || part == ".")
            || file.enclosed_name().is_none()
            || file.is_symlink()
        {
            return Err(MediaError::Corrupt("unsafe archive entry".into()));
        }
        if file.is_file() && (name == binary_name || name.ends_with(&suffix)) {
            if selected.replace(i).is_some() {
                return Err(MediaError::Corrupt("multiple matching binaries".into()));
            }
            if file.size() > limit {
                return Err(MediaError::Corrupt(
                    "component binary exceeds size limit".into(),
                ));
            }
        }
    }
    let index = selected
        .ok_or_else(|| MediaError::Corrupt(format!("{binary_name} not found in archive")))?;
    let file = archive
        .by_index(index)
        .map_err(|e| MediaError::Corrupt(e.to_string()))?;
    read_component_bounded(file, limit)
}

// Enforce the limit on actual bytes emitted by the decoder, independent of
// ZIP metadata. Read at most one byte beyond the limit to detect overflow.
fn read_component_bounded(reader: impl Read, limit: u64) -> Result<Vec<u8>, MediaError> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| MediaError::Corrupt(e.to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(MediaError::Corrupt(
            "component binary exceeds size limit".into(),
        ));
    }
    Ok(bytes)
}

/// Publisher hosts component downloads may redirect between (C10).
#[cfg(not(feature = "play-safe"))]
const COMPONENT_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "dl.deno.land",
    "www.gyan.dev",
    "gyan.dev",
];

#[cfg(not(feature = "play-safe"))]
fn component_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let url = attempt.url();
        let allowed = url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|host| COMPONENT_HOSTS.contains(&host));
        if !allowed {
            attempt.error("component download redirect outside publisher hosts")
        } else if attempt.previous().len() > 10 {
            attempt.error("too many component download redirects")
        } else {
            attempt.follow()
        }
    })
}

#[cfg(not(feature = "play-safe"))]
fn http_client() -> Result<reqwest::blocking::Client, MediaError> {
    http_client_with_timeout(std::time::Duration::from_secs(300))
}

#[cfg(not(feature = "play-safe"))]
fn http_client_with_timeout(
    total: std::time::Duration,
) -> Result<reqwest::blocking::Client, MediaError> {
    reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(total)
        .redirect(component_redirect_policy())
        .build()
        .map_err(|e| MediaError::Http(http_err_text(e)))
}

/// reqwest error text including the full source chain — the top-level
/// Display alone hides the real cause (DNS, TLS, redirect limits).
#[cfg(not(feature = "play-safe"))]
fn http_err_text(e: reqwest::Error) -> String {
    // without_url: a redirect target can be a signed CDN URL; its
    // query must not reach error messages or logs.
    let e = e.without_url();
    let mut text = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(err) = src {
        text.push_str(": ");
        text.push_str(&err.to_string());
        src = err.source();
    }
    text
}

/// Component downloads/checksums only ever come from the pinned
/// publisher hosts over https (Medium-26). Redirects to signed CDN
/// URLs are followed by reqwest, but the initial URL we construct
/// must be one of these.
#[cfg(not(feature = "play-safe"))]
fn validate_component_url(url: &str) -> Result<(), MediaError> {
    let parsed =
        reqwest::Url::parse(url).map_err(|_| MediaError::Http("invalid component URL".into()))?;
    let host = parsed.host_str().unwrap_or_default();
    let allowed = parsed.scheme() == "https"
        && matches!(
            host,
            "github.com" | "dl.deno.land" | "www.gyan.dev" | "gyan.dev"
        );
    if allowed {
        Ok(())
    } else {
        Err(MediaError::Http(format!(
            "refusing component download from unpinned host {host}"
        )))
    }
}

#[cfg(not(feature = "play-safe"))]
fn http_get_bytes(url: &str) -> Result<Vec<u8>, MediaError> {
    validate_component_url(url)?;
    let response = http_client()?
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| MediaError::Http(http_err_text(e)))?;
    if response
        .content_length()
        .is_some_and(|len| len > MAX_COMPONENT_DOWNLOAD)
    {
        return Err(MediaError::Corrupt(
            "component download exceeds size limit".into(),
        ));
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_COMPONENT_DOWNLOAD + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| MediaError::Http(e.to_string()))?;
    if bytes.len() as u64 > MAX_COMPONENT_DOWNLOAD {
        return Err(MediaError::Corrupt(
            "component download exceeds size limit".into(),
        ));
    }
    Ok(bytes)
}

#[cfg(not(feature = "play-safe"))]
fn http_get_text(url: &str) -> Result<String, MediaError> {
    validate_component_url(url)?;
    let resp = http_client_with_timeout(std::time::Duration::from_secs(60))?
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| MediaError::Http(http_err_text(e)))?;
    const MAX_METADATA: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    resp.take(MAX_METADATA + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| MediaError::Http(e.to_string()))?;
    if bytes.len() as u64 > MAX_METADATA {
        return Err(MediaError::Corrupt(
            "component metadata exceeds size limit".into(),
        ));
    }
    String::from_utf8(bytes).map_err(|e| MediaError::Corrupt(e.to_string()))
}

/// GET and return the final URL after redirects (release tag probe).
/// GET `url` following at most one redirect and return the URL the
/// response was served from — for GitHub `releases/latest/download`
/// probes this is the first hop, which still carries the release tag.
#[cfg(not(feature = "play-safe"))]
fn http_get_redirect_hop(url: &str) -> Result<String, MediaError> {
    // Do not follow: the first `Location` carries the release tag, and
    // GitHub now chains through a signed CDN hop that a redirect limit
    // of one rejects with "error following redirect".
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| MediaError::Http(http_err_text(e)))?;
    let resp = client
        .get(url)
        .send()
        .map_err(|e| MediaError::Http(http_err_text(e)))?;
    if let Some(loc) = resp.headers().get(reqwest::header::LOCATION) {
        let loc = loc
            .to_str()
            .map_err(|e| MediaError::Http(format!("bad redirect location: {e}")))?;
        let base = reqwest::Url::parse(url)
            .map_err(|e| MediaError::Http(format!("bad probe url: {e}")))?;
        let joined = base
            .join(loc)
            .map_err(|e| MediaError::Http(format!("bad redirect location: {e}")))?;
        return Ok(joined.to_string());
    }
    Ok(resp.url().to_string())
}

/// GitHub REST fallback for the latest release tag of `repo`
/// (`owner/name`). GitHub requires a User-Agent header.
#[cfg(not(feature = "play-safe"))]
fn github_latest_tag(repo: &str) -> Result<String, MediaError> {
    let client = http_client_with_timeout(std::time::Duration::from_secs(60))?;
    let resp = client
        .get(format!(
            "https://api.github.com/repos/{repo}/releases/latest"
        ))
        .header(reqwest::header::USER_AGENT, "getrix")
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| MediaError::Http(http_err_text(e)))?;
    let mut bytes = Vec::new();
    resp.take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| MediaError::Http(e.to_string()))?;
    if bytes.len() > 1024 * 1024 {
        return Err(MediaError::Http("GitHub API response too large".into()));
    }
    let text = String::from_utf8(bytes)
        .map_err(|e| MediaError::Http(format!("bad GitHub API response: {e}")))?;
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| MediaError::Http(format!("bad GitHub API response: {e}")))?;
    v.get("tag_name")
        .and_then(serde_json::Value::as_str)
        .map(String::from)
        .ok_or_else(|| MediaError::Http("GitHub API response has no tag_name".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("getrix-components-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(feature = "play-safe")]
    #[test]
    fn play_safe_has_no_self_update_path() {
        let root = temp_root("play-safe");
        let mgr = ComponentManager::new(root.clone());
        let status = mgr
            .check_updates(ComponentKind::YtDlp, "stable", true)
            .unwrap();
        assert!(!status.update_available && !status.checked);
        assert!(mgr.auto_update_all().is_empty());
        assert!(mgr.install(ComponentKind::YtDlp, "stable").is_err());
        assert!(mgr
            .install_if_missing(ComponentKind::YtDlp, "stable")
            .is_err());
        assert!(mgr.latest_release(ComponentKind::YtDlp, "stable").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn checksum_exact_name_and_lone_hash() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let text = format!("{a}  yt-dlp_linux_aarch64\n{b}  yt-dlp_linux\n");
        assert_eq!(parse_checksum(&text, "yt-dlp_linux"), Some(b));
        assert_eq!(parse_checksum(&format!("{a}\n"), "ffmpeg.zip"), Some(a));
        assert_eq!(parse_checksum("no hashes here", "x"), None);
    }

    #[test]
    fn same_version_reinstall_and_rollback_tiebreak() {
        let root = temp_root("reinstall");
        let mgr = ComponentManager::new(root.clone());
        let v1 = b"binary-v1".to_vec();
        mgr.install_bytes(ComponentKind::YtDlp, "1.0", &v1, &sha256_hex(&v1), "stable")
            .unwrap();
        // Same version again (repair): must succeed, not wedge (C10).
        let v1b = b"binary-v1-repaired".to_vec();
        mgr.install_bytes(
            ComponentKind::YtDlp,
            "1.0",
            &v1b,
            &sha256_hex(&v1b),
            "stable",
        )
        .unwrap();
        let v2 = b"binary-v2".to_vec();
        mgr.install_bytes(ComponentKind::YtDlp, "2.0", &v2, &sha256_hex(&v2), "stable")
            .unwrap();
        // Same-second installs: rollback goes to 1.0 by sequence (C33).
        assert_eq!(mgr.rollback(ComponentKind::YtDlp).unwrap(), "1.0");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn version_ordering_refuses_downgrades() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("2026.12.24", "2026.12.01"), Some(Greater));
        assert_eq!(compare_versions("2026.11.30", "2026.12.01"), Some(Less));
        assert_eq!(compare_versions("v2.1.0", "2.0.9"), Some(Greater));
        assert_eq!(compare_versions("7.1", "7.1.0"), Some(Equal));
        assert_eq!(compare_versions("release", "7.1"), None);
        assert!(is_newer_version("2026.12.24", Some("2026.12.01")));
        assert!(!is_newer_version("2026.11.01", Some("2026.12.01")));
        assert!(!is_newer_version("2026.12.01", Some("2026.12.01")));
        assert!(is_newer_version("2026.12.01", None));
    }

    #[test]
    fn rollback_refuses_tampered_binary() {
        let root = temp_root("tamper");
        let mgr = ComponentManager::new(root.clone());
        let v1 = b"binary-v1".to_vec();
        mgr.install_bytes(ComponentKind::YtDlp, "1.0", &v1, &sha256_hex(&v1), "stable")
            .unwrap();
        let v2 = b"binary-v2".to_vec();
        mgr.install_bytes(ComponentKind::YtDlp, "2.0", &v2, &sha256_hex(&v2), "stable")
            .unwrap();
        let old = mgr
            .version_dir(ComponentKind::YtDlp, "1.0")
            .join(ComponentKind::YtDlp.binary_name());
        std::fs::write(&old, b"tampered!").unwrap();
        assert!(mgr.rollback(ComponentKind::YtDlp).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ffmpeg_version_from_gyan_package_url() {
        assert_eq!(
            parse_ffmpeg_version(
                "https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.1-essentials_build.zip"
            ),
            Some("9.1".into())
        );
        assert_eq!(
            parse_ffmpeg_version(
                "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip"
            ),
            None
        );
        assert_eq!(parse_ffmpeg_version("https://x/ffmpeg-../evil.zip"), None);
    }

    #[test]
    fn install_state_reported_and_stale_staging_cleaned() {
        let root = temp_root("state");
        let mgr = ComponentManager::new(root.clone());
        // Leftover staging from an interrupted install.
        let stale = root.join(".staging-ffmpeg-release-99999");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("ffmpeg"), b"partial").unwrap();
        mgr.mark_install_started(ComponentKind::YtDlp);
        let items = mgr.list_all_checked().unwrap();
        assert!(items[0].installing);
        assert!(items[0].install_error.is_none());
        mgr.mark_install_finished(ComponentKind::YtDlp, Some("offline".into()));
        let items = mgr.list_all_checked().unwrap();
        assert!(!items[0].installing);
        assert_eq!(items[0].install_error.as_deref(), Some("offline"));
        // The next install removes the stale staging directory.
        let v1 = b"binary-v1".to_vec();
        mgr.install_bytes(ComponentKind::YtDlp, "1.0", &v1, &sha256_hex(&v1), "stable")
            .unwrap();
        assert!(!stale.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ffmpeg_zip_installs_ffprobe_alongside() {
        let root = temp_root("ffprobe");
        let mgr = ComponentManager::new(root.clone());
        let mut zip_bytes = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(Cursor::new(&mut zip_bytes));
            let options = zip::write::SimpleFileOptions::default();
            let dir = "ffmpeg-9.1-essentials_build/bin";
            writer
                .start_file(
                    format!("{dir}/{}", ComponentKind::Ffmpeg.binary_name()),
                    options,
                )
                .unwrap();
            writer.write_all(b"ffmpeg-binary").unwrap();
            let probe = if cfg!(windows) {
                "ffprobe.exe"
            } else {
                "ffprobe"
            };
            writer
                .start_file(format!("{dir}/{probe}"), options)
                .unwrap();
            writer.write_all(b"ffprobe-binary").unwrap();
            writer.finish().unwrap();
        }
        mgr.install_bytes(
            ComponentKind::Ffmpeg,
            "9.1",
            &zip_bytes,
            &sha256_hex(&zip_bytes),
            "stable",
        )
        .unwrap();
        let dir = mgr.version_dir(ComponentKind::Ffmpeg, "9.1");
        assert!(dir.join(ComponentKind::Ffmpeg.binary_name()).exists());
        let probe = if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        };
        assert_eq!(std::fs::read(dir.join(probe)).unwrap(), b"ffprobe-binary");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn detect_system_skips_relative_path_entries() {
        // A planted ./yt-dlp in cwd must not be selected via an empty
        // or relative PATH entry (C11). PATH is process-global; this
        // test only asserts the helper-level policy via a manager
        // rooted elsewhere and an absolute entry that has no binary.
        let root = temp_root("detect");
        let _mgr = ComponentManager::new(root.clone());
        assert!(!is_executable_file(&root));
        let plain = root.join("yt-dlp");
        std::fs::write(&plain, b"x").unwrap();
        assert!(!is_executable_file(&plain));
        let _ = std::fs::remove_dir_all(&root);
    }
}
