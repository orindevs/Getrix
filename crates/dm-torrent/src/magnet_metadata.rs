//! Bounded BEP 9 metadata assembly. The hash is over original info bytes.
//! This is not a peer client or tracker/DHT discovery implementation.
use crate::{metainfo, security::MAX_METAINFO_BYTES, TorrentError};
use sha1::{Digest, Sha1};
const BLOCK: usize = 16 * 1024;
fn bad(s: &str) -> TorrentError {
    TorrentError::Rejected(s.into())
}
#[derive(Debug)]
pub struct MetadataAssembler {
    expected: [u8; 20],
    data: Vec<u8>,
    received: Vec<bool>,
    remaining: usize,
}
impl MetadataAssembler {
    pub fn new(size: usize, expected: [u8; 20]) -> Result<Self, TorrentError> {
        if size == 0 || size > MAX_METAINFO_BYTES {
            return Err(bad("advertised metadata size outside bounds"));
        }
        let count = size.div_ceil(BLOCK);
        Ok(Self {
            expected,
            data: vec![0; size],
            received: vec![false; count],
            remaining: count,
        })
    }
    pub fn block_count(&self) -> usize {
        self.received.len()
    }
    pub fn accept(&mut self, index: usize, bytes: &[u8]) -> Result<(), TorrentError> {
        if index >= self.received.len() {
            return Err(bad("metadata block index outside bounds"));
        }
        let start = index * BLOCK;
        let len = BLOCK.min(self.data.len() - start);
        if bytes.len() != len {
            return Err(bad("invalid metadata block length"));
        }
        if self.received[index] {
            if self.data[start..start + len] != *bytes {
                return Err(bad("conflicting duplicate metadata block"));
            }
            return Ok(());
        }
        self.data[start..start + len].copy_from_slice(bytes);
        self.received[index] = true;
        self.remaining -= 1;
        Ok(())
    }
    pub fn finish(self) -> Result<(Vec<u8>, metainfo::Metainfo), TorrentError> {
        if self.remaining != 0 {
            return Err(bad("metadata incomplete"));
        }
        if Sha1::digest(&self.data).as_slice() != self.expected {
            return Err(bad("metadata infohash mismatch"));
        }
        let mut torrent = Vec::with_capacity(self.data.len() + 8);
        torrent.extend_from_slice(b"d4:info");
        torrent.extend_from_slice(&self.data);
        torrent.push(b'e');
        // The reconstructed envelope adds 8 bytes; cap still applies to the
        // complete metadata object and therefore may reject a max-size info.
        let validated = metainfo::validate(&torrent)?;
        Ok((self.data, validated))
    }
}
