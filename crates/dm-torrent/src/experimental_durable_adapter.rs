//! Experimental librqbit adapter: independently trusted persistent scratch
//! root, bounded pending pieces, no application integration or cleanup.
use crate::{
    experimental_durable_store::DurableStore,
    metainfo::{self, Metainfo},
    selection, TorrentError,
};
use anyhow::{bail, Context};
use librqbit::{
    storage::{StorageFactory, StorageFactoryExt, TorrentStorage},
    ManagedTorrentShared, TorrentMetadata,
};
use sha1::{Digest, Sha1};
use std::{
    collections::HashMap,
    fs::File,
    path::Path,
    sync::{Arc, Mutex},
};
const MAX_PENDING: usize = 64 * 1024 * 1024;
// The payload cap alone is insufficient: many small pieces or highly
// fragmented blocks can otherwise consume unbounded bookkeeping memory.
const MAX_PENDING_PIECES: usize = 8192;
const MAX_PENDING_FRAGMENTS: usize = 32_768;
struct Pending {
    bytes: Vec<u8>,
    ranges: Vec<(usize, usize)>,
    bad: bool,
    read_until: usize,
}
#[derive(Default)]
struct PendingState {
    pieces: HashMap<usize, Pending>,
    bytes: usize,
    fragments: usize,
}
impl PendingState {
    fn insert(&mut self, index: usize, p: Pending) {
        assert!(!self.pieces.contains_key(&index));
        self.bytes += p.bytes.len();
        self.fragments += p.ranges.len();
        self.pieces.insert(index, p);
    }
    fn remove(&mut self, index: &usize) -> Option<Pending> {
        let p = self.pieces.remove(index)?;
        self.bytes -= p.bytes.len();
        self.fragments -= p.ranges.len();
        Some(p)
    }
}
#[derive(Clone)]
pub struct DurableFactory {
    meta: Arc<Metainfo>,
    files: Arc<Vec<(u64, u64)>>,
    store: Arc<DurableStore>,
    pending: Arc<Mutex<PendingState>>,
    missing_first_one: Arc<Vec<bool>>,
    selected_pieces: Arc<Vec<bool>>,
}
pub struct DurableStorage {
    factory: DurableFactory,
}
impl DurableFactory {
    pub fn open(root: File, meta: Metainfo) -> Result<Self, TorrentError> {
        let all = vec![true; meta.files.len()];
        Self::open_selected(root, meta, &all)
    }
    /// Laboratory static selection: engine writes are accepted only for pieces
    /// intersecting selected files, including shared boundary pieces. Does not
    /// delete old pieces, constrain direct store access, or support changing the
    /// selection of an active factory. Not a quota or production boundary.
    pub fn open_selected(
        root: File,
        meta: Metainfo,
        selected: &[bool],
    ) -> Result<Self, TorrentError> {
        let selected_pieces = Arc::new(selection::required_pieces(&meta, selected)?);
        let mut files = Vec::with_capacity(meta.files.len());
        let mut total = 0u64;
        for file in &meta.files {
            files.push((total, file.length));
            total = total
                .checked_add(file.length)
                .ok_or_else(|| TorrentError::Rejected("file layout overflow".into()))?;
        }
        if total != meta.total_size {
            return Err(TorrentError::Rejected("file layout mismatch".into()));
        }
        let store = DurableStore::open(
            root,
            meta.total_size,
            meta.piece_length,
            meta.pieces.clone(),
        )?;
        // librqbit's initial scan stops reading the rest of a file after one
        // storage read error. Represent missing pieces as deterministic bytes
        // whose full-piece hash differs from the expected digest, so later
        // valid pieces can still be discovered. These bytes are never stored.
        let mut patterns = HashMap::new();
        let mut missing_first_one = Vec::with_capacity(meta.pieces.len());
        for (index, expected) in meta.pieces.iter().enumerate() {
            let base = index as u64 * meta.piece_length;
            let size = meta.piece_length.min(meta.total_size - base);
            let pair = patterns
                .entry(size)
                .or_insert_with(|| (pattern_hash(size, false), pattern_hash(size, true)));
            if *expected == pair.0 && *expected == pair.1 {
                return Err(TorrentError::Rejected(
                    "missing-piece patterns collide".into(),
                ));
            }
            missing_first_one.push(*expected == pair.0);
        }
        Ok(Self {
            selected_pieces,
            missing_first_one: Arc::new(missing_first_one),
            meta: Arc::new(meta),
            files: Arc::new(files),
            store: Arc::new(store),
            pending: Arc::new(Mutex::new(PendingState::default())),
        })
    }
    pub fn store(&self) -> Arc<DurableStore> {
        self.store.clone()
    }
    fn write_piece(&self, index: usize, offset: u64, bytes: &[u8]) -> anyhow::Result<()> {
        if !self.selected_pieces.get(index).copied().unwrap_or(false) {
            bail!("piece outside static file selection");
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if self
            .store
            .is_verified(index)
            .map_err(|e| anyhow::anyhow!(e))?
        {
            let mut old = vec![0; bytes.len()];
            self.store
                .read_verified(index, offset, &mut old)
                .map_err(|e| anyhow::anyhow!(e))?;
            if old != bytes {
                bail!("conflicting write to verified piece");
            }
            return Ok(());
        }
        let base = (index as u64)
            .checked_mul(self.meta.piece_length)
            .context("piece offset overflow")?;
        if index >= self.meta.pieces.len() || base >= self.meta.total_size {
            bail!("invalid piece");
        }
        let size = usize::try_from(self.meta.piece_length.min(self.meta.total_size - base))?;
        let offset = usize::try_from(offset)?;
        let end = offset
            .checked_add(bytes.len())
            .context("block offset overflow")?;
        if bytes.is_empty() || end > size {
            bail!("invalid block bounds");
        }
        if !pending.pieces.contains_key(&index) {
            if pending.pieces.len() >= MAX_PENDING_PIECES {
                bail!("too many pending pieces");
            }
            if pending.fragments >= MAX_PENDING_FRAGMENTS {
                bail!("too many pending fragments globally");
            }
            if pending
                .bytes
                .checked_add(size)
                .is_none_or(|n| n > MAX_PENDING)
            {
                bail!("pending piece memory limit exceeded");
            }
            pending.insert(
                index,
                Pending {
                    bytes: vec![0; size],
                    ranges: Vec::new(),
                    bad: false,
                    read_until: 0,
                },
            );
        }
        let total_ranges = pending.fragments;
        let (total_after, good_complete) = {
            let p = pending
                .pieces
                .get_mut(&index)
                .context("pending piece missing")?;
            let previous_range_count = p.ranges.len();
            let mut ranges = if p.bad { Vec::new() } else { p.ranges.clone() };
            ranges.push((offset, end));
            ranges.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::new();
            for (start, end) in ranges {
                if let Some(last) = merged.last_mut() {
                    if start <= last.1 {
                        last.1 = last.1.max(end);
                        continue;
                    }
                }
                merged.push((start, end));
            }
            let total_after = total_ranges - previous_range_count + merged.len();
            if merged.len() > 4096 || total_after > MAX_PENDING_FRAGMENTS {
                bail!("too many pending fragments");
            }
            if p.bad {
                p.bad = false;
                p.read_until = 0;
            }
            p.bytes[offset..end].copy_from_slice(bytes);
            p.ranges = merged;
            let complete = p.ranges.as_slice() == [(0, size)];
            let good = complete && Sha1::digest(&p.bytes).as_slice() == self.meta.pieces[index];
            if complete && !good {
                p.bad = true;
                p.read_until = 0;
            }
            (total_after, good)
        };
        pending.fragments = total_after;
        if good_complete {
            let complete = pending.remove(&index).context("pending piece missing")?;
            self.store
                .commit_piece(index, &complete.bytes)
                .map_err(|e| anyhow::anyhow!(e))?;
        }
        Ok(())
    }
    fn read_piece(&self, index: usize, offset: u64, out: &mut [u8]) -> anyhow::Result<()> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pending.pieces.get_mut(&index).filter(|p| p.bad) {
            let start = usize::try_from(offset)?;
            let end = start.checked_add(out.len()).context("offset overflow")?;
            out.copy_from_slice(
                p.bytes
                    .get(start..end)
                    .context("candidate read outside piece")?,
            );
            if start <= p.read_until {
                p.read_until = p.read_until.max(end);
            }
            if p.read_until == p.bytes.len() {
                pending.remove(&index);
            }
            return Ok(());
        }
        let base = (index as u64)
            .checked_mul(self.meta.piece_length)
            .context("piece offset overflow")?;
        let first_one = *self.missing_first_one.get(index).context("invalid piece")?;
        let size = self.meta.piece_length.min(self.meta.total_size - base);
        if offset
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > size)
        {
            bail!("piece read outside layout");
        }
        if !self
            .store
            .is_verified(index)
            .map_err(|e| anyhow::anyhow!(e))?
        {
            out.fill(0);
            if first_one && offset == 0 && !out.is_empty() {
                out[0] = 1;
            }
            return Ok(());
        }
        self.store
            .read_verified(index, offset, out)
            .map_err(|e| anyhow::anyhow!(e))
    }
}
fn pattern_hash(size: u64, first_one: bool) -> [u8; 20] {
    let mut hash = Sha1::new();
    let mut left = size;
    if first_one && left > 0 {
        hash.update([1]);
        left -= 1;
    }
    let zero = [0u8; 65536];
    while left > 0 {
        let n = left.min(zero.len() as u64) as usize;
        hash.update(&zero[..n]);
        left -= n as u64;
    }
    hash.finalize().into()
}
impl StorageFactory for DurableFactory {
    type Storage = DurableStorage;
    fn create(
        &self,
        _: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<DurableStorage> {
        let mut raw = b"d4:info".to_vec();
        raw.extend_from_slice(&metadata.info_bytes);
        raw.push(b'e');
        if metainfo::validate(&raw).map_err(|e| anyhow::anyhow!(e))? != *self.meta
            || metadata.file_infos.len() != self.files.len()
        {
            bail!("durable layout mismatch");
        }
        for (actual, (offset, len)) in metadata.file_infos.iter().zip(self.files.iter()) {
            if actual.offset_in_torrent != *offset || actual.len != *len || actual.attrs.padding {
                bail!("durable rejects padding or layout mismatch");
            }
        }
        Ok(DurableStorage {
            factory: self.clone(),
        })
    }
    fn clone_box(&self) -> librqbit::storage::BoxStorageFactory {
        self.clone().boxed()
    }
}
impl DurableStorage {
    fn absolute(&self, id: usize, offset: u64, len: usize) -> anyhow::Result<u64> {
        let (base, size) = *self.factory.files.get(id).context("unknown file")?;
        if offset.checked_add(len as u64).context("offset overflow")? > size {
            bail!("file range outside layout");
        }
        Ok(base + offset)
    }
    fn split(&self, pos: u64, left: usize) -> anyhow::Result<(usize, u64, usize)> {
        let size = self.factory.meta.piece_length;
        let index = usize::try_from(pos / size)?;
        let offset = pos % size;
        Ok((index, offset, (size - offset).min(left as u64) as usize))
    }
}
impl TorrentStorage for DurableStorage {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> anyhow::Result<()> {
        Ok(())
    }
    fn pread_exact(&self, id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let mut pos = self.absolute(id, offset, buf.len())?;
        let mut done = 0;
        while done < buf.len() {
            let (i, o, n) = self.split(pos, buf.len() - done)?;
            self.factory.read_piece(i, o, &mut buf[done..done + n])?;
            pos += n as u64;
            done += n;
        }
        Ok(())
    }
    fn pwrite_all(&self, id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        let mut pos = self.absolute(id, offset, buf.len())?;
        // Reject a mixed allowed/denied file write before accepting any bytes.
        // A skipped file can share one allowed boundary piece and continue
        // into an unselected piece; do not partially mutate it on rejection.
        if !buf.is_empty() {
            let end = pos
                .checked_add(buf.len() as u64)
                .context("write end overflow")?;
            let first = usize::try_from(pos / self.factory.meta.piece_length)?;
            let last = usize::try_from((end - 1) / self.factory.meta.piece_length)?;
            if self
                .factory
                .selected_pieces
                .get(first..=last)
                .is_none_or(|v| v.iter().any(|allowed| !allowed))
            {
                bail!("write crosses static selection boundary");
            }
        }
        let mut done = 0;
        while done < buf.len() {
            let (i, o, n) = self.split(pos, buf.len() - done)?;
            self.factory.write_piece(i, o, &buf[done..done + n])?;
            pos += n as u64;
            done += n;
        }
        Ok(())
    }
    fn ensure_file_length(&self, id: usize, len: u64) -> anyhow::Result<()> {
        if self.factory.files.get(id).context("unknown file")?.1 != len {
            bail!("unexpected file length");
        }
        Ok(())
    }
    fn remove_file(&self, _: usize, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    fn remove_directory_if_empty(&self, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(Self {
            factory: self.factory.clone(),
        }))
    }
}
