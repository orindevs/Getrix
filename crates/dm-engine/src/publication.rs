//! Experimental, opt-in publication proof. Only the non-default research
//! feature wires this into the download manager and engine. A hard link identifies the exact file without trusting a
//! filename, size or timestamp; unsupported filesystems fail closed.
//!
//! It is not yet a complete power-loss protocol: callers need a durable
//! database handoff, safe cleanup and platform/filesystem verification.

use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

/// Outcome of inspecting a publication proof without changing any files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofState {
    /// Proof points to both the partial file and destination: publication ran.
    Published,
    /// Destination is absent and proof still points to the partial file.
    Prepared,
    /// Missing, mismatched, unsafe or otherwise insufficient evidence.
    Ambiguous,
}

/// Derive a proof path bound to a destination and a unique, durable run ID.
/// A new run must never reuse an old run ID. The ID is restricted so it cannot
/// escape the destination directory.
pub fn proof_path(dest: &Path, id: &str) -> io::Result<PathBuf> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid proof id",
        ));
    }
    let name = dest.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination needs a filename")
    })?;
    let mut proof = name.to_os_string();
    proof.push(".getrix-proof-");
    proof.push(id);
    Ok(dest.with_file_name(proof))
}

/// Prepare a proof linked to the synchronized partial file, without replacing
/// any existing proof. The caller must have stopped and synced all writers.
/// The research-only engine caller is disabled by default.
pub fn prepare(part: &Path, dest: &Path, id: &str) -> io::Result<PathBuf> {
    ensure_supported()?;
    ensure_regular(part)?;
    // Data must reach the filesystem before evidence of completion is linked.
    fs::File::open(part)?.sync_all()?;
    let proof = proof_path(dest, id)?;
    fs::hard_link(part, &proof)?;
    sync_parent(&proof)?;
    Ok(proof)
}

/// Atomically publish a prepared partial file without replacing any existing
/// destination. Keep the proof and partial link until the database handoff.
pub fn publish(part: &Path, dest: &Path, id: &str) -> io::Result<()> {
    let proof = proof_path(dest, id)?;
    if !same_regular_file(&proof, part)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "publication proof does not match partial file",
        ));
    }
    fs::hard_link(part, dest)?;
    // The destination must be durable before the database records completion.
    // On error both links are retained for conservative restart inspection.
    sync_parent(dest)
}

/// Experimental Linux publication anchored to the open writer, not the partial
/// pathname. The caller must stop all writes before calling this function.
/// The destination directory is pinned for both links and directory sync.
/// Proofs still require a safe restart protocol; path replacement and external
/// modification of names after this call remain outside its guarantees.
#[cfg(feature = "experimental-publication-proof")]
pub(crate) fn publish_open_file(
    file: &fs::File,
    dest: &Path,
    id: &str,
) -> Result<(), crate::EngineError> {
    publish_open_file_with_sync(file, dest, id, |dir| dir.sync_all())
}

#[cfg(feature = "experimental-publication-proof")]
fn publish_open_file_with_sync(
    file: &fs::File,
    dest: &Path,
    id: &str,
    mut sync_dir: impl FnMut(&fs::File) -> io::Result<()>,
) -> Result<(), crate::EngineError> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        let proof = proof_path(dest, id)?;
        let name = dest.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "destination needs a filename")
        })?;
        let proof_name = proof
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "proof needs a filename"))?;
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let dir = fs::File::open(parent)?;
        if !dir.metadata()?.is_dir() || !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "publication requires a regular file and directory",
            )
            .into());
        }
        file.sync_all()?;
        let source = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid file descriptor"))?;
        let link = |target: &std::ffi::OsStr| -> io::Result<()> {
            let target = CString::new(target.as_bytes()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid destination name")
            })?;
            // SAFETY: source and target are NUL-terminated C strings alive for
            // the call; dir and file descriptors remain open throughout it.
            // AT_SYMLINK_FOLLOW resolves /proc/self/fd to the held inode.
            let rc = unsafe {
                libc::linkat(
                    libc::AT_FDCWD,
                    source.as_ptr(),
                    dir.as_raw_fd(),
                    target.as_ptr(),
                    libc::AT_SYMLINK_FOLLOW,
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        };
        match link(proof_name) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(crate::EngineError::PublicationUnconfirmed)
            }
            Err(e) => return Err(e.into()),
        }
        // Once evidence exists, even an error or a destination collision is
        // ambiguous. Never downgrade this to an ordinary resumable failure.
        sync_dir(&dir).map_err(|_| crate::EngineError::PublicationUnconfirmed)?;
        link(name).map_err(|_| crate::EngineError::PublicationUnconfirmed)?;
        sync_dir(&dir).map_err(|_| crate::EngineError::PublicationUnconfirmed)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, dest, id, &mut sync_dir);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "open-file publication proof is Linux-only",
        )
        .into())
    }
}

/// Inspect proof ownership. A missing destination permits resume only when the
/// proof and partial file still refer to the same regular file. I/O errors are
/// returned rather than treated as missing. Non-Unix identity is unsupported.
pub fn inspect(part: &Path, dest: &Path, id: &str) -> io::Result<ProofState> {
    let proof = proof_path(dest, id)?;
    if !exists(&proof)? {
        return Ok(ProofState::Ambiguous);
    }
    if exists(dest)? {
        return Ok(if same_regular_file(&proof, dest)? {
            ProofState::Published
        } else {
            ProofState::Ambiguous
        });
    }
    if exists(part)? && same_regular_file(&proof, part)? {
        Ok(ProofState::Prepared)
    } else {
        Ok(ProofState::Ambiguous)
    }
}

#[cfg(unix)]
fn ensure_supported() -> io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn ensure_supported() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "publication proof is not implemented on this platform",
    ))
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) -> io::Result<()> {
    ensure_supported()
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn ensure_regular(path: &Path) -> io::Result<Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "proof requires regular files",
        ));
    }
    Ok(metadata)
}

#[cfg(unix)]
fn same_regular_file(a: &Path, b: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let a = ensure_regular(a)?;
    let b = ensure_regular(b)?;
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

#[cfg(not(unix))]
fn same_regular_file(_a: &Path, _b: &Path) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "publication identity is not implemented on this platform",
    ))
}
