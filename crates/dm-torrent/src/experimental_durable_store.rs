//! Linux-only research store. Requires a separately trusted, non-mutating root
//! and trusted procfs. Has a conservative laboratory logical-byte quota and
//! cooperative lock; no cleanup or production crash/filesystem guarantees.
use crate::TorrentError;
use rustix::fs::{flock, linkat, openat, AtFlags, FlockOperation, Mode, OFlags};
use sha1::{Digest, Sha1};
use std::{
    fs::File,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    sync::Mutex,
};
const MAX_PIECES: usize = 500_000;
const MAX_ENTRIES: usize = 1_000_000;
const MAX_PIECE: u64 = 16 * 1024 * 1024;
fn failed(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
fn rejected(s: &str) -> TorrentError {
    TorrentError::Rejected(s.into())
}

pub struct DurableStore {
    root: File,
    total: u64,
    piece_length: u64,
    hashes: Vec<[u8; 20]>,
    quota: u64,
    state: Mutex<State>,
}
struct State {
    names: Vec<Option<String>>,
    used: u64,
}
/// Instrumentation for kill/failure experiments. Observers run while the
/// store mutex is held and MUST NOT call back into the same store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitBoundary {
    StagedWritten,
    FileSynced,
    Linked,
    DirectorySynced,
}
impl DurableStore {
    pub fn open(
        root: File,
        total: u64,
        piece_length: u64,
        hashes: Vec<[u8; 20]>,
    ) -> Result<Self, TorrentError> {
        // Default permits one full replacement of corrupted pieces. A caller
        // with tighter limits may supply its own budget below.
        Self::open_with_quota(root, total, piece_length, hashes, total.saturating_mul(2))
    }
    /// Counts logical lengths of every existing regular file in this scratch
    /// directory, including invalid/orphan pieces and unrelated files. This is
    /// not a filesystem quota: blocks, metadata, subdirectories, hardlink
    /// accounting and concurrent external mutations need separate controls.
    pub fn open_with_quota(
        root: File,
        total: u64,
        piece_length: u64,
        hashes: Vec<[u8; 20]>,
        quota: u64,
    ) -> Result<Self, TorrentError> {
        if !root.metadata().map_err(failed)?.is_dir()
            || piece_length == 0
            || piece_length > MAX_PIECE
            || hashes.len() > MAX_PIECES
            || total.div_ceil(piece_length) != hashes.len() as u64
        {
            return Err(rejected("invalid durable store layout"));
        }
        // Fresh open file description matters: a cloned caller descriptor
        // could otherwise share a flock and admit two store instances.
        let root = File::from(
            openat(
                &root,
                ".",
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(failed)?,
        );
        flock(&root, FlockOperation::NonBlockingLockExclusive).map_err(failed)?;
        let mut names = vec![None; hashes.len()];
        let mut count = 0usize;
        let mut used = 0u64;
        let proc_path = format!("/proc/self/fd/{}", root.as_raw_fd());
        for entry in std::fs::read_dir(proc_path).map_err(failed)? {
            count += 1;
            if count > MAX_ENTRIES {
                return Err(rejected("durable store directory entry limit exceeded"));
            }
            let entry = entry.map_err(failed)?;
            // Does not follow a symlink. The root must be trusted and not
            // independently mutated; this is not hostile-directory traversal.
            let metadata = std::fs::symlink_metadata(entry.path()).map_err(failed)?;
            if metadata.is_dir() {
                return Err(rejected("scratch root contains a directory"));
            }
            if metadata.is_file() {
                used = used
                    .checked_add(metadata.len())
                    .ok_or_else(|| rejected("scratch quota overflow"))?;
                if used > quota {
                    return Err(rejected("scratch quota exceeded during recovery"));
                }
            }
            let name = match entry.file_name().into_string() {
                Ok(n) => n,
                Err(_) => continue,
            };
            let Some(index) = parse_name(&name) else {
                continue;
            };
            if index >= hashes.len() || names[index].is_some() {
                continue;
            }
            let len = piece_size(total, piece_length, index)?;
            if read_candidate(&root, &name, len, &hashes[index]).is_ok() {
                names[index] = Some(name);
            }
        }
        Ok(Self {
            root,
            total,
            piece_length,
            hashes,
            quota,
            state: Mutex::new(State { names, used }),
        })
    }
    pub fn matches_layout(&self, total: u64, piece_length: u64, hashes: &[[u8; 20]]) -> bool {
        self.total == total && self.piece_length == piece_length && self.hashes == hashes
    }
    /// Reports the last successful recovery/read/commit state; read_verified
    /// always rehashes because a file can be damaged after this snapshot.
    pub fn is_verified(&self, index: usize) -> Result<bool, TorrentError> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(state
            .names
            .get(index)
            .ok_or_else(|| rejected("invalid piece"))?
            .is_some())
    }
    pub fn commit_piece(&self, index: usize, bytes: &[u8]) -> Result<(), TorrentError> {
        self.commit_piece_observed(index, bytes, |_| Ok(()))
    }
    /// Laboratory fault/kill hook. An error after `Linked` may leave a
    /// visible orphan; no callback is a proof of power-loss durability.
    pub fn commit_piece_observed(
        &self,
        index: usize,
        bytes: &[u8],
        mut observer: impl FnMut(CommitBoundary) -> Result<(), TorrentError>,
    ) -> Result<(), TorrentError> {
        let expected = self
            .hashes
            .get(index)
            .ok_or_else(|| rejected("invalid piece"))?;
        let size = piece_size(self.total, self.piece_length, index)?;
        if bytes.len() as u64 != size || Sha1::digest(bytes).as_slice() != expected {
            return Err(rejected("piece hash or length mismatch"));
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(name) = state.names[index].as_deref() {
            if read_candidate(&self.root, name, size, expected).is_ok() {
                return Ok(());
            }
            state.names[index] = None;
        }
        let next_used = state
            .used
            .checked_add(size)
            .filter(|n| *n <= self.quota)
            .ok_or_else(|| rejected("scratch quota exceeded"))?;
        let fd = openat(
            &self.root,
            ".",
            OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(failed)?;
        let mut staged = File::from(fd);
        staged.write_all(bytes).map_err(failed)?;
        observer(CommitBoundary::StagedWritten)?;
        staged.sync_all().map_err(failed)?;
        observer(CommitBoundary::FileSynced)?;
        let mut random = [0u8; 16];
        File::open("/dev/urandom")
            .map_err(failed)?
            .read_exact(&mut random)
            .map_err(failed)?;
        let suffix = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let name = format!("piece-{index:08x}-{suffix}");
        let proc_fd = format!("/proc/self/fd/{}", staged.as_raw_fd());
        linkat(
            &staged,
            proc_fd.as_str(),
            &self.root,
            name.as_str(),
            AtFlags::SYMLINK_FOLLOW,
        )
        .map_err(failed)?;
        // Charge as soon as the link succeeds, even if sync fails. A failed
        // sync means visibility without confirmed durability; recovery will
        // count and rehash the orphan. Never remove unknown files here.
        state.used = next_used;
        observer(CommitBoundary::Linked)?;
        self.root.sync_all().map_err(failed)?;
        observer(CommitBoundary::DirectorySynced)?;
        state.names[index] = Some(name);
        Ok(())
    }
    pub fn read_verified(
        &self,
        index: usize,
        offset: u64,
        out: &mut [u8],
    ) -> Result<(), TorrentError> {
        let expected = self
            .hashes
            .get(index)
            .ok_or_else(|| rejected("invalid piece"))?;
        let size = piece_size(self.total, self.piece_length, index)?;
        let end = offset
            .checked_add(out.len() as u64)
            .filter(|end| *end <= size)
            .ok_or_else(|| rejected("read outside piece"))?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let name = state.names[index]
            .as_deref()
            .ok_or_else(|| rejected("piece not verified"))?;
        match read_candidate(&self.root, name, size, expected) {
            Ok(data) => {
                out.copy_from_slice(&data[offset as usize..end as usize]);
                Ok(())
            }
            Err(error) => {
                state.names[index] = None;
                Err(error)
            }
        }
    }
}
fn piece_size(total: u64, piece_length: u64, index: usize) -> Result<u64, TorrentError> {
    let base = (index as u64)
        .checked_mul(piece_length)
        .filter(|base| *base < total)
        .ok_or_else(|| rejected("invalid piece"))?;
    Ok(piece_length.min(total - base))
}
fn parse_name(name: &str) -> Option<usize> {
    let rest = name.strip_prefix("piece-")?;
    let (index, suffix) = rest.split_once('-')?;
    if index.len() != 8
        || suffix.len() != 32
        || !index.bytes().all(|b| b.is_ascii_hexdigit())
        || !suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    usize::from_str_radix(index, 16).ok()
}
fn read_candidate(
    root: &File,
    name: &str,
    len: u64,
    expected: &[u8; 20],
) -> Result<Vec<u8>, TorrentError> {
    let fd = openat(
        root,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(failed)?;
    let mut file = File::from(fd);
    let m = file.metadata().map_err(failed)?;
    if !m.is_file() || m.nlink() != 1 || m.len() != len {
        return Err(rejected("invalid piece file"));
    }
    let mut data = vec![0; len as usize];
    file.read_exact(&mut data).map_err(failed)?;
    if Sha1::digest(&data).as_slice() != expected {
        return Err(rejected("piece hash mismatch"));
    }
    Ok(data)
}
