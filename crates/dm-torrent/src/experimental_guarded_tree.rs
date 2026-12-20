//! Guarded-root multifile publication experiment. A trusted, non-mutating
//! destination subtree and trusted procfs are required. No automatic cleanup.
use crate::{
    experimental_stable_root::{Publication, StableRoot},
    experimental_verified_source::VerifiedSource,
    metainfo, selection, TorrentError,
};
use rustix::fs::{linkat, mkdirat, openat, renameat_with, AtFlags, Mode, OFlags, RenameFlags};
use sha1::{Digest, Sha1};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    os::fd::AsRawFd,
};
fn failed(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
fn rejected(s: &str) -> TorrentError {
    TorrentError::Rejected(s.into())
}
fn open_dir(parent: &File, name: &str) -> Result<File, TorrentError> {
    Ok(File::from(
        openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(failed)?,
    ))
}
// Only reuse a directory which this stage created for the exact logical
// path. An unexpected EXIST may be a filesystem alias (e.g. case folding or
// a short name), not the same metadata directory. Fail rather than merge it.
// This ledger is not a defense against later same-UID stage mutation.
#[derive(Default)]
struct StageDirectories {
    nodes: BTreeMap<(usize, String), usize>,
    next: usize,
}
impl StageDirectories {
    fn descend(
        &mut self,
        parent: &File,
        parent_id: usize,
        name: &str,
    ) -> Result<(File, usize), TorrentError> {
        let key = (parent_id, name.to_owned());
        if let Some(id) = self.nodes.get(&key) {
            return Ok((open_dir(parent, name)?, *id));
        }
        mkdirat(parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR).map_err(failed)?;
        parent.sync_all().map_err(failed)?;
        let dir = open_dir(parent, name)?;
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| rejected("too many directories"))?;
        self.nodes.insert(key, self.next);
        Ok((dir, self.next))
    }
}
fn unnamed(dir: &File) -> Result<File, TorrentError> {
    Ok(File::from(
        openat(
            dir,
            ".",
            OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(failed)?,
    ))
}
fn link_file(file: &File, dir: &File, name: &str) -> Result<(), TorrentError> {
    let proc_fd = format!("/proc/self/fd/{}", file.as_raw_fd());
    linkat(file, proc_fd.as_str(), dir, name, AtFlags::SYMLINK_FOLLOW).map_err(failed)
}
impl StableRoot {
    /// Publishes selected files from validated v1 multifile metadata as a new
    /// tree. Requires a private destination/stage not concurrently mutated by
    /// any process of the same UID; this is NOT a general-purpose sandbox.
    /// Stage directories are intentionally retained on failure.
    pub fn publish_tree(
        &self,
        torrent: &[u8],
        store: &dyn VerifiedSource,
        selected: &[bool],
    ) -> Result<Publication, TorrentError> {
        let meta = metainfo::validate(torrent)?;
        if selected.len() != meta.files.len()
            || !selected.iter().any(|x| *x)
            || meta.files.iter().any(|f| f.path.len() < 2)
            || !store.matches_layout(meta.total_size, meta.piece_length, &meta.pieces)
        {
            return Err(rejected("invalid selection or multifile layout"));
        }
        // Verify every piece overlapping a selected file before creating any
        // destination names. Shared pieces still need to be wholly present.
        let required = selection::required_pieces(&meta, selected)?;
        for (i, _) in required
            .iter()
            .enumerate()
            .filter(|(_, required)| **required)
        {
            let base = i as u64 * meta.piece_length;
            let len = meta.piece_length.min(meta.total_size - base) as usize;
            let mut bytes = vec![0; len];
            store.read_verified(i, 0, &mut bytes)?;
            if Sha1::digest(&bytes).as_slice() != meta.pieces[i] {
                return Err(rejected("source piece hash mismatch"));
            }
        }
        let mut random = [0u8; 16];
        File::open("/dev/urandom")
            .map_err(failed)?
            .read_exact(&mut random)
            .map_err(failed)?;
        let name = format!(
            ".getrix-stage-{}",
            random
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        // mkdirat is exclusive; no existing stage is ever used or removed.
        mkdirat(&self.0, name.as_str(), Mode::RUSR | Mode::WUSR | Mode::XUSR).map_err(failed)?;
        self.0.sync_all().map_err(failed)?;
        let stage = open_dir(&self.0, &name)?;
        let mut pos = 0u64;
        let mut dirs = StageDirectories::default();
        // Copy complete pieces as verified snapshots, and reuse a boundary
        // piece across adjacent files. Never repeatedly rehash 16 MiB for
        // each 64 KiB read, and never publish bytes not rechecked on copy.
        let mut cached_piece: Option<(usize, Vec<u8>)> = None;
        for (file, chosen) in meta.files.iter().zip(selected) {
            let next = pos
                .checked_add(file.length)
                .ok_or_else(|| rejected("file offset overflow"))?;
            if *chosen {
                let mut parent = stage.try_clone().map_err(failed)?;
                let mut parent_id = 0;
                for component in &file.path[1..file.path.len() - 1] {
                    (parent, parent_id) = dirs.descend(&parent, parent_id, component)?;
                }
                let mut output = unnamed(&parent)?;
                let mut cur = pos;
                while cur < next {
                    let index = usize::try_from(cur / meta.piece_length).map_err(failed)?;
                    let offset = usize::try_from(cur % meta.piece_length).map_err(failed)?;
                    if cached_piece.as_ref().is_none_or(|(i, _)| *i != index) {
                        let base = index as u64 * meta.piece_length;
                        let len = usize::try_from(meta.piece_length.min(meta.total_size - base))
                            .map_err(failed)?;
                        let mut data = vec![0; len];
                        store.read_verified(index, 0, &mut data)?;
                        if Sha1::digest(&data).as_slice() != meta.pieces[index] {
                            return Err(rejected("source piece hash mismatch during publication"));
                        }
                        cached_piece = Some((index, data));
                    }
                    let data = &cached_piece.as_ref().expect("piece just cached").1;
                    let n = usize::try_from((next - cur).min((data.len() - offset) as u64))
                        .map_err(failed)?;
                    output
                        .write_all(&data[offset..offset + n])
                        .map_err(failed)?;
                    cur += n as u64;
                }
                output.sync_all().map_err(failed)?;
                link_file(
                    &output,
                    &parent,
                    file.path
                        .last()
                        .ok_or_else(|| rejected("empty file path"))?,
                )?;
                parent.sync_all().map_err(failed)?;
            }
            pos = next;
        }
        stage.sync_all().map_err(failed)?;
        renameat_with(
            &self.0,
            name.as_str(),
            &self.0,
            meta.name.as_str(),
            RenameFlags::NOREPLACE,
        )
        .map_err(failed)?;
        Ok(match self.0.sync_all() {
            Ok(()) => Publication::Confirmed,
            Err(e) => Publication::DirectorySyncUnconfirmed(e.to_string()),
        })
    }
}
