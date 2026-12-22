//! Engine errors, mapped to the typed `dm-core` error for API/CLI surfaces.

use dm_core::DmError;

/// Errors returned by the download engine.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// User cancelled the download (state is persisted for resume).
    #[error("cancelled")]
    Cancelled,
    /// Local filesystem or network I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A publication operation failed after creating run evidence. The file
    /// may already be published; retain all artifacts for manual review.
    #[error("publication outcome unconfirmed")]
    PublicationUnconfirmed,
    /// Probing the URL failed.
    #[error("probe failed: {0}")]
    Probe(String),
    /// Server answered a ranged request with 200: ranges refused or the
    /// validator changed. Internal signal to restart the attempt once.
    #[error("server refused ranges (HTTP {0})")]
    RangesRefused(u16),
    /// Unexpected HTTP status.
    #[error("http status {0}")]
    Http(u16),
    /// Destination file already exists and overwrite was not allowed.
    #[error("file exists: {0}")]
    FileExists(String),
    /// Invalid options or corrupt resume state.
    #[error("invalid: {0}")]
    Invalid(String),
    /// Not enough free disk space for the preallocation.
    #[error("not enough disk space: need {need} bytes, have {have}")]
    NoSpace {
        /// Bytes needed.
        need: u64,
        /// Bytes available.
        have: u64,
    },
    /// Network request failed after all retries.
    #[error("network error: {0}")]
    Network(String),
    /// Internal: lease abandoned because the worker was too slow
    /// (<25% of the median worker speed, docs/10 §6). The range goes
    /// back to the planner; never surfaces as a download failure.
    #[error("lease replaced (slow worker)")]
    Replaced,
}

impl EngineError {
    /// Converts to the shared typed error (`code`, `message`, `retryable`, `hint`).
    pub fn to_dm_error(&self) -> DmError {
        match self {
            EngineError::Cancelled => {
                DmError::retryable("cancelled", "download cancelled", "resume to continue")
            }
            EngineError::Replaced => {
                DmError::retryable("replaced", "connection replaced (too slow)", "retry")
            }
            EngineError::Io(e) => io_to_dm_error(e),
            EngineError::PublicationUnconfirmed => DmError::retryable(
                "completion_unconfirmed",
                "Publication could not be confirmed",
                "Inspect the destination, partial and proof files before retrying",
            ),
            EngineError::Probe(m) => DmError::retryable(
                "probe_failed",
                m.clone(),
                "check the URL and your connection",
            ),
            EngineError::RangesRefused(s) => DmError::retryable(
                "ranges_refused",
                format!("server refused ranged requests (HTTP {s})"),
                "retry — Getrix will use a single connection",
            ),
            EngineError::Http(s) => {
                let retryable = *s == 429 || *s >= 500;
                let mut e = DmError::new(format!("http_{s}"), format!("server returned HTTP {s}"));
                e.retryable = retryable;
                if *s == 429 {
                    e.hint = Some("the server asked us to slow down; retry later".into());
                }
                e
            }
            EngineError::FileExists(p) => DmError::retryable(
                "file_exists",
                format!("a file named {p} already exists in the save folder"),
                "retry — Getrix will save it with a new name, like file (1).bin",
            ),
            EngineError::Invalid(m) => DmError::new("invalid", m.clone()),
            EngineError::NoSpace { need, have } => DmError::new(
                "no_space",
                format!("not enough disk space: need {need} bytes, have {have}"),
            ),
            EngineError::Network(m) => DmError::retryable(
                "network_error",
                m.clone(),
                "check your connection and retry",
            ),
        }
    }
}

fn is_disk_full(e: &std::io::Error) -> bool {
    // ENOSPC=28 (Unix); ERROR_HANDLE_DISK_FULL=39 / ERROR_DISK_FULL=112
    // (Windows). Raw codes are platform-specific, hence the cfg split.
    #[cfg(windows)]
    let raw = matches!(e.raw_os_error(), Some(39 | 112));
    #[cfg(not(windows))]
    let raw = e.raw_os_error() == Some(28);
    e.kind() == std::io::ErrorKind::StorageFull || raw
}

fn is_name_too_long(e: &std::io::Error) -> bool {
    // ENAMETOOLONG=36 (Unix); ERROR_INVALID_NAME=123 /
    // ERROR_FILENAME_EXCED_RANGE=206 (Windows).
    #[cfg(windows)]
    {
        matches!(e.raw_os_error(), Some(123 | 206))
    }
    #[cfg(not(windows))]
    {
        e.raw_os_error() == Some(36)
    }
}

/// True for local I/O failures that retrying the transfer cannot fix
/// (disk full, permission, missing/invalid destination): the download
/// must fail promptly with a plain-language reason instead of burning
/// every retry re-reading bytes it cannot store.
pub(crate) fn io_is_fatal(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        e.kind(),
        StorageFull | PermissionDenied | ReadOnlyFilesystem | NotFound | AlreadyExists
    ) || is_disk_full(e)
        || is_name_too_long(e)
}

fn io_to_dm_error(e: &std::io::Error) -> DmError {
    use std::io::ErrorKind::*;
    // Raw codes cover platforms whose ErrorKind mapping is coarser:
    // ENOSPC=28, ENAMETOOLONG=36, Windows ERROR_HANDLE_DISK_FULL=39,
    // ERROR_DISK_FULL=112, ERROR_INVALID_NAME=123,
    // ERROR_FILENAME_EXCED_RANGE=206.
    if is_disk_full(e) {
        return DmError {
            code: "no_space".into(),
            message: "not enough disk space to save this download".into(),
            retryable: false,
            hint: Some("free disk space or choose another folder, then retry".into()),
        };
    }
    if is_name_too_long(e) {
        return DmError {
            code: "path_too_long".into(),
            message: "the destination path or file name is too long or invalid".into(),
            retryable: false,
            hint: Some("choose a folder with a shorter path, then retry".into()),
        };
    }
    match e.kind() {
        PermissionDenied | ReadOnlyFilesystem => DmError {
            code: "permission_denied".into(),
            message: "Getrix cannot write to the destination folder".into(),
            retryable: false,
            hint: Some("choose another folder or fix its permissions, then retry".into()),
        },
        NotFound => DmError {
            code: "destination_missing".into(),
            message: "a file or folder needed for this download is missing".into(),
            retryable: false,
            hint: Some("check the destination folder still exists, then retry".into()),
        },
        AlreadyExists => DmError::retryable(
            "file_exists",
            "a file with this name already exists in the save folder",
            "retry — Getrix will save it with a new name, like file (1).bin",
        ),
        WouldBlock => DmError::retryable(
            "destination_busy",
            "another download is already using this file name",
            "retry — Getrix will save it with a new name, like file (1).bin",
        ),
        _ => DmError::retryable(
            "io_error",
            e.to_string(),
            "check the destination folder and free disk space",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_full_and_permission_are_plain_and_not_auto_retryable() {
        for (kind, code) in [
            (std::io::ErrorKind::StorageFull, "no_space"),
            (std::io::ErrorKind::PermissionDenied, "permission_denied"),
            (std::io::ErrorKind::NotFound, "destination_missing"),
        ] {
            let err = EngineError::Io(std::io::Error::from(kind));
            let dm = err.to_dm_error();
            assert_eq!(dm.code, code);
            assert!(!dm.retryable, "{code}");
            assert!(io_is_fatal(&std::io::Error::from(kind)));
        }
        // Platform raw codes: ENOSPC/ENAMETOOLONG on Unix,
        // ERROR_DISK_FULL/ERROR_FILENAME_EXCED_RANGE on Windows.
        #[cfg(windows)]
        let (full, long) = (112, 206);
        #[cfg(not(windows))]
        let (full, long) = (28, 36);
        let dm = EngineError::Io(std::io::Error::from_raw_os_error(full)).to_dm_error();
        assert_eq!(dm.code, "no_space");
        let dm = EngineError::Io(std::io::Error::from_raw_os_error(long)).to_dm_error();
        assert_eq!(dm.code, "path_too_long");
        assert!(!dm.retryable);
        // Transient I/O stays retryable.
        let dm =
            EngineError::Io(std::io::Error::from(std::io::ErrorKind::Interrupted)).to_dm_error();
        assert_eq!(dm.code, "io_error");
        assert!(dm.retryable);
    }
}
