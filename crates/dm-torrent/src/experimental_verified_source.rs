//! Private-implementation interface shared by the experimental publishers.
//! Not a production trust boundary or a general external storage interface.
use crate::{experimental_piece_store::PieceStore, TorrentError};

mod sealed {
    pub trait Sealed {}
}
/// Publisher input is restricted to the reviewed laboratory stores; accepting
/// arbitrary implementations would allow bytes to change after verification.
pub trait VerifiedSource: sealed::Sealed {
    fn matches_layout(&self, total: u64, piece_length: u64, hashes: &[[u8; 20]]) -> bool;
    fn read_verified(&self, index: usize, offset: u64, out: &mut [u8]) -> Result<(), TorrentError>;
}
impl sealed::Sealed for PieceStore {}
impl VerifiedSource for PieceStore {
    fn matches_layout(&self, total: u64, piece_length: u64, hashes: &[[u8; 20]]) -> bool {
        PieceStore::matches_layout(self, total, piece_length, hashes)
    }
    fn read_verified(&self, index: usize, offset: u64, out: &mut [u8]) -> Result<(), TorrentError> {
        PieceStore::read_verified(self, index, offset, out)
    }
}
#[cfg(target_os = "linux")]
impl sealed::Sealed for crate::experimental_durable_store::DurableStore {}
#[cfg(target_os = "linux")]
impl VerifiedSource for crate::experimental_durable_store::DurableStore {
    fn matches_layout(&self, total: u64, piece_length: u64, hashes: &[[u8; 20]]) -> bool {
        self.matches_layout(total, piece_length, hashes)
    }
    fn read_verified(&self, index: usize, offset: u64, out: &mut [u8]) -> Result<(), TorrentError> {
        crate::experimental_durable_store::DurableStore::read_verified(self, index, offset, out)
    }
}
