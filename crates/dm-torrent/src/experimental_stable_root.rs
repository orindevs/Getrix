//! Research only: accept a destination directory only when every ancestor
//! is protected from unprivileged renames. Not a complete storage sandbox.
//!
//! Assumes trustworthy local filesystem permission and mount semantics, no
//! privileged attacker, and no mount-table changes during use. In particular,
//! it does not protect children against hostile processes of the same UID.
use crate::{
    experimental_verified_source::VerifiedSource, metainfo::Metainfo, security::validate_component,
    TorrentError,
};
use rustix::fs::{linkat, openat, AtFlags, Mode, OFlags};
use sha1::{Digest, Sha1};
use std::{
    fs::File,
    io::Write,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Component, Path},
};

fn reject(s: &str) -> TorrentError {
    TorrentError::Rejected(s.into())
}
fn fail(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
fn protected_parent(dir: &File) -> Result<(), TorrentError> {
    let m = dir.metadata().map_err(fail)?;
    // The effective group ACL mask is represented by group mode bits. No
    // group/other write means named non-owner ACL entries cannot write either.
    if !m.is_dir() || m.uid() != 0 || m.mode() & 0o022 != 0 {
        return Err(reject(
            "ancestor must be root-owned and not group/other writable",
        ));
    }
    Ok(())
}
/// Opens an existing, private user-owned destination beneath root-owned,
/// non-writable ancestors, without following symlinks. Restrictive by design:
/// ordinary destinations below a user-writable home directory are rejected.
///
/// Do not treat this as protection from root, a hostile filesystem, changes to
/// mounts, or concurrent same-UID mutation inside the selected directory.
pub struct StableRoot(pub(crate) File);

pub fn open_stable_root(path: &Path) -> Result<StableRoot, TorrentError> {
    let uid = rustix::process::geteuid().as_raw();
    if uid == 0 {
        return Err(reject("running as root is not supported"));
    }
    let mut parts = Vec::new();
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(reject("destination must be absolute"));
    }
    for part in components {
        match part {
            Component::Normal(p) => parts.push(p),
            _ => return Err(reject("invalid destination component")),
        }
    }
    if parts.is_empty() {
        return Err(reject("filesystem root cannot be the destination"));
    }
    let mut dir = File::open("/").map_err(fail)?;
    for (index, name) in parts.iter().enumerate() {
        protected_parent(&dir)?;
        let fd = openat(
            &dir,
            *name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(fail)?;
        dir = File::from(fd);
        if index + 1 == parts.len() {
            let m = dir.metadata().map_err(fail)?;
            if !m.is_dir() || m.uid() != uid || m.mode() & 0o077 != 0 {
                return Err(reject("destination must be user-owned and private"));
            }
        }
    }
    Ok(StableRoot(dir))
}

/// Distinguishes a visible file from a fully confirmed directory sync. Never
/// retry automatically after the latter outcome: the target already exists.
#[derive(Debug, PartialEq, Eq)]
pub enum Publication {
    Confirmed,
    DirectorySyncUnconfirmed(String),
}

impl StableRoot {
    /// Laboratory single-file publication. All bytes are rehashed while copied
    /// into an unnamed inode; only then is it linked into the pinned root.
    /// No replacement or cleanup of existing names is attempted.
    pub fn publish_one(
        &self,
        meta: &Metainfo,
        store: &dyn VerifiedSource,
    ) -> Result<Publication, TorrentError> {
        validate_component(&meta.name)?;
        if meta.files.len() != 1
            || meta.files[0].path != [meta.name.clone()]
            || meta.files[0].length != meta.total_size
            || meta.piece_length == 0
            || meta.piece_length > 16 * 1024 * 1024
            || meta.total_size.div_ceil(meta.piece_length) != meta.pieces.len() as u64
            || !store.matches_layout(meta.total_size, meta.piece_length, &meta.pieces)
        {
            return Err(reject("invalid single-file verification layout"));
        }
        let fd = openat(
            &self.0,
            ".",
            OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(fail)?;
        let mut staged = File::from(fd);
        for (index, expected) in meta.pieces.iter().enumerate() {
            let base = (index as u64)
                .checked_mul(meta.piece_length)
                .ok_or_else(|| reject("piece offset overflow"))?;
            let len =
                usize::try_from(meta.piece_length.min(meta.total_size - base)).map_err(fail)?;
            let mut piece = vec![0u8; len];
            store.read_verified(index, 0, &mut piece)?;
            if Sha1::digest(&piece).as_slice() != expected {
                return Err(reject("source piece hash mismatch"));
            }
            staged.write_all(&piece).map_err(fail)?;
        }
        staged.sync_all().map_err(fail)?;
        // AT_EMPTY_PATH can require CAP_DAC_READ_SEARCH. Linux documents
        // following our own procfs descriptor link as an unprivileged route.
        // This prototype assumes /proc/self/fd is trusted and fails closed if
        // procfs or filesystem support is missing; it never copies by path.
        let proc_fd = format!("/proc/self/fd/{}", staged.as_raw_fd());
        linkat(
            &staged,
            proc_fd.as_str(),
            &self.0,
            meta.name.as_str(),
            AtFlags::SYMLINK_FOLLOW,
        )
        .map_err(fail)?;
        match self.0.sync_all() {
            Ok(()) => Ok(Publication::Confirmed),
            Err(e) => Ok(Publication::DirectorySyncUnconfirmed(e.to_string())),
        }
    }
}
