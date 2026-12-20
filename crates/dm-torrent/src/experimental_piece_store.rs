//! Experimental volatile scratch pieces. No resume or destination publication.
//! Anonymous scratch files are not a substitute for a trusted root, quotas,
//! a durability protocol, or secure final publication.
use crate::TorrentError;
use sha1::{Digest, Sha1};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Mutex,
};

struct Piece {
    ranges: Vec<(u64, u64)>,
    verified: bool,
    bad_candidate: bool,
}
struct State {
    file: File,
    pieces: Vec<Piece>,
    range_count: usize,
}
pub struct PieceStore {
    state: Mutex<State>,
    hashes: Vec<[u8; 20]>,
    piece_length: u64,
    total: u64,
}
fn fail(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
fn reject(s: &str) -> TorrentError {
    TorrentError::Rejected(s.into())
}
impl PieceStore {
    /// Creates an anonymous scratch file in an independently trusted directory.
    /// Space is not reserved; caller must supply quota and free-space policy.
    pub fn new(
        root: &Path,
        total: u64,
        piece_length: u64,
        hashes: Vec<[u8; 20]>,
    ) -> Result<Self, TorrentError> {
        if piece_length == 0
            || piece_length > 16 * 1024 * 1024
            || total.div_ceil(piece_length) != hashes.len() as u64
            || hashes.len() > 500_000
        {
            return Err(reject("invalid or oversized piece layout"));
        }
        let file = tempfile::tempfile_in(root).map_err(fail)?;
        let pieces = (0..hashes.len())
            .map(|_| Piece {
                ranges: Vec::new(),
                verified: false,
                bad_candidate: false,
            })
            .collect();
        Ok(Self {
            state: Mutex::new(State {
                file,
                pieces,
                range_count: 0,
            }),
            hashes,
            piece_length,
            total,
        })
    }
    pub fn matches_layout(&self, total: u64, piece_length: u64, hashes: &[[u8; 20]]) -> bool {
        self.total == total && self.piece_length == piece_length && self.hashes == hashes
    }
    fn range(&self, index: usize, offset: u64, len: usize) -> Result<(u64, u64), TorrentError> {
        let base = (index as u64)
            .checked_mul(self.piece_length)
            .filter(|_| index < self.hashes.len())
            .ok_or_else(|| reject("invalid piece"))?;
        let size = self.piece_length.min(self.total - base);
        let end = offset
            .checked_add(len as u64)
            .filter(|end| *end <= size)
            .ok_or_else(|| reject("block outside piece"))?;
        Ok((base + offset, end))
    }
    /// Writes one block; returns true only when the entire piece has been
    /// explicitly staged and passes SHA-1. A sparse zero region never counts as
    /// present merely because it hashes to the expected all-zero digest.
    pub fn write_block(
        &self,
        index: usize,
        offset: u64,
        bytes: &[u8],
    ) -> Result<bool, TorrentError> {
        self.write_block_inner(index, offset, bytes, false)
    }

    /// Engine-only: leave a completed bad candidate readable for librqbit's
    /// checksum, rather than turning a peer hash failure into a fatal I/O error.
    pub(crate) fn write_engine_block(
        &self,
        index: usize,
        offset: u64,
        bytes: &[u8],
    ) -> Result<bool, TorrentError> {
        self.write_block_inner(index, offset, bytes, true)
    }
    fn write_block_inner(
        &self,
        index: usize,
        offset: u64,
        bytes: &[u8],
        engine: bool,
    ) -> Result<bool, TorrentError> {
        if bytes.is_empty() {
            return Err(reject("empty block"));
        }
        let (absolute, end) = self.range(index, offset, bytes.len())?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.pieces[index].verified {
            state.file.seek(SeekFrom::Start(absolute)).map_err(fail)?;
            let mut existing = vec![0u8; bytes.len()];
            state.file.read_exact(&mut existing).map_err(fail)?;
            return if existing == bytes {
                Ok(true)
            } else {
                Err(reject("verified piece is immutable"))
            };
        }
        // A new write begins a fresh attempt; stale candidate bytes are not coverage.
        state.pieces[index].bad_candidate = false;
        // Bound fragmented writes before touching the scratch file. The global
        // cap prevents a peer from distributing fragments across many pieces.
        let old_count = state.pieces[index].ranges.len();
        let mut ranges = state.pieces[index].ranges.clone();
        ranges.push((offset, end));
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut() {
                if start <= last.1 {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            merged.push((start, end));
        }
        let new_count = state.range_count - old_count + merged.len();
        if merged.len() > 4096 || new_count > 65_536 {
            return Err(reject("too many staged fragments"));
        }
        // A write_all failure may follow a partial overlapping write. The old
        // coverage can no longer be trusted, so discard it on either error.
        let write_result = state
            .file
            .seek(SeekFrom::Start(absolute))
            .and_then(|_| state.file.write_all(bytes));
        if let Err(error) = write_result {
            state.range_count -= state.pieces[index].ranges.len();
            state.pieces[index].ranges.clear();
            return Err(fail(error));
        }
        state.pieces[index].ranges = merged;
        state.range_count = new_count;
        let base = index as u64 * self.piece_length;
        let size = self.piece_length.min(self.total - base);
        if state.pieces[index].ranges.as_slice() != [(0, size)] {
            return Ok(false);
        }
        state.file.seek(SeekFrom::Start(base)).map_err(fail)?;
        let mut hash = Sha1::new();
        let mut left = size;
        let mut buf = [0u8; 65536];
        while left > 0 {
            let n = usize::try_from(left.min(buf.len() as u64)).map_err(fail)?;
            state.file.read_exact(&mut buf[..n]).map_err(fail)?;
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        if hash.finalize().as_slice() != self.hashes[index] {
            state.range_count -= state.pieces[index].ranges.len();
            state.pieces[index].ranges.clear();
            state.pieces[index].bad_candidate = engine;
            return if engine {
                Ok(false)
            } else {
                Err(reject("piece hash mismatch"))
            };
        }
        state.pieces[index].verified = true;
        state.range_count -= state.pieces[index].ranges.len();
        state.pieces[index].ranges.clear();
        Ok(true)
    }
    pub fn read_verified(
        &self,
        index: usize,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<(), TorrentError> {
        let (absolute, _) = self.range(index, offset, buf.len())?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.pieces[index].verified {
            return Err(reject("piece not verified"));
        }
        state.file.seek(SeekFrom::Start(absolute)).map_err(fail)?;
        state.file.read_exact(buf).map_err(fail)
    }
    /// For the experimental engine only. A bad complete candidate is never
    /// exposed through read_verified and is replaced on the next write.
    pub(crate) fn read_for_engine(
        &self,
        index: usize,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<(), TorrentError> {
        let (absolute, _) = self.range(index, offset, buf.len())?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.pieces[index].verified && !state.pieces[index].bad_candidate {
            return Err(reject("piece not ready for checksum"));
        }
        state.file.seek(SeekFrom::Start(absolute)).map_err(fail)?;
        state.file.read_exact(buf).map_err(fail)
    }
    pub fn is_verified(&self, index: usize) -> Result<bool, TorrentError> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(state
            .pieces
            .get(index)
            .ok_or_else(|| reject("invalid piece"))?
            .verified)
    }
}
