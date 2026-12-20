//! Shared-payload adapter for direct-download and torrent budgets.
use dm_engine::bandwidth::BandwidthBudget;
use dm_torrent::rqbit_backend::GetrixDownloadBudget;
use std::{future::Future, pin::Pin, sync::Arc};

/// Connect a torrent session to the same payload token budget as direct jobs.
/// Torrent requests reserve before sending; direct jobs reserve after reads.
/// Neither control covers all protocol traffic or unsolicited payload.
pub struct SharedTorrentDownloadBudget(pub Arc<BandwidthBudget>);

impl GetrixDownloadBudget for SharedTorrentDownloadBudget {
    fn acquire(&self, bytes: u32) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.0.acquire_async(u64::from(bytes)))
    }
}
