//! Volatile research adapter. No durable resume or production storage.
use crate::{
    experimental_piece_store::PieceStore,
    metainfo::{self, Metainfo},
    TorrentError,
};
use anyhow::{bail, Context};
use librqbit::{
    storage::{StorageFactory, StorageFactoryExt, TorrentStorage},
    ManagedTorrentShared, TorrentMetadata,
};
use std::{path::Path, sync::Arc};

#[derive(Clone)]
pub struct ScratchFactory {
    meta: Arc<Metainfo>,
    store: Arc<PieceStore>,
    files: Arc<Vec<(u64, u64)>>,
}
pub struct ScratchStorage {
    factory: ScratchFactory,
}
impl ScratchFactory {
    pub fn new(root: &Path, meta: Metainfo) -> Result<Self, TorrentError> {
        let store = Arc::new(PieceStore::new(
            root,
            meta.total_size,
            meta.piece_length,
            meta.pieces.clone(),
        )?);
        let mut offset = 0u64;
        let mut files = Vec::with_capacity(meta.files.len());
        for file in &meta.files {
            files.push((offset, file.length));
            offset = offset
                .checked_add(file.length)
                .ok_or_else(|| TorrentError::Rejected("file layout overflow".into()))?;
        }
        if offset != meta.total_size {
            return Err(TorrentError::Rejected("file layout mismatch".into()));
        }
        Ok(Self {
            meta: Arc::new(meta),
            store,
            files: Arc::new(files),
        })
    }
    pub fn store(&self) -> Arc<PieceStore> {
        self.store.clone()
    }
}
impl StorageFactory for ScratchFactory {
    type Storage = ScratchStorage;
    fn create(
        &self,
        _: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<ScratchStorage> {
        let mut raw = b"d4:info".to_vec();
        raw.extend_from_slice(&metadata.info_bytes);
        raw.push(b'e');
        let checked = metainfo::validate(&raw).map_err(|e| anyhow::anyhow!(e))?;
        if checked != *self.meta || metadata.file_infos.len() != self.files.len() {
            bail!("scratch layout mismatch");
        }
        for (actual, (offset, len)) in metadata.file_infos.iter().zip(self.files.iter()) {
            if actual.offset_in_torrent != *offset || actual.len != *len || actual.attrs.padding {
                bail!("scratch rejects mismatched or padding file layout");
            }
        }
        Ok(ScratchStorage {
            factory: self.clone(),
        })
    }
    fn clone_box(&self) -> librqbit::storage::BoxStorageFactory {
        self.clone().boxed()
    }
}
impl ScratchStorage {
    fn absolute(&self, id: usize, offset: u64, len: usize) -> anyhow::Result<u64> {
        let (base, size) = *self.factory.files.get(id).context("unknown file")?;
        if offset.checked_add(len as u64).context("offset overflow")? > size {
            bail!("file range out of bounds");
        }
        Ok(base + offset)
    }
    fn split(&self, absolute: u64, remaining: usize) -> anyhow::Result<(usize, u64, usize)> {
        let size = self.factory.meta.piece_length;
        let index = usize::try_from(absolute / size)?;
        let offset = absolute % size;
        Ok((
            index,
            offset,
            (size - offset).min(remaining as u64) as usize,
        ))
    }
}
impl TorrentStorage for ScratchStorage {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> anyhow::Result<()> {
        Ok(())
    }
    fn pread_exact(&self, id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let mut pos = self.absolute(id, offset, buf.len())?;
        let mut done = 0;
        while done < buf.len() {
            let (i, o, n) = self.split(pos, buf.len() - done)?;
            self.factory
                .store
                .read_for_engine(i, o, &mut buf[done..done + n])
                .map_err(|e| anyhow::anyhow!(e))?;
            done += n;
            pos += n as u64;
        }
        Ok(())
    }
    fn pwrite_all(&self, id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        let mut pos = self.absolute(id, offset, buf.len())?;
        let mut done = 0;
        while done < buf.len() {
            let (i, o, n) = self.split(pos, buf.len() - done)?;
            self.factory
                .store
                .write_engine_block(i, o, &buf[done..done + n])
                .map_err(|e| anyhow::anyhow!(e))?;
            done += n;
            pos += n as u64;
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
