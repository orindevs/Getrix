use arc_swap::ArcSwapOption;
use governor::DefaultDirectRateLimiter as RateLimiter;
use governor::Quota;
use serde::Deserialize;
use serde::Serialize;
use std::num::NonZeroU32;
use std::sync::Arc;

/// Optional caller-owned aggregate download-payload reservation.
/// Dropping the returned future must cancel the wait. Reservations happen
/// before requests, and do not account for unsolicited or protocol bytes.
pub trait GetrixDownloadBudget: Send + Sync {
    fn acquire(&self, bytes: u32) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>;
}

#[derive(Default, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitsConfig {
    pub upload_bps: Option<NonZeroU32>,
    pub download_bps: Option<NonZeroU32>,
}

struct LimiterInstance {
    limiter: RateLimiter,
    burst: NonZeroU32,
}

struct Limit {
    limiter: ArcSwapOption<LimiterInstance>,
    current_bps: std::sync::atomic::AtomicU32,
    changes: tokio::sync::watch::Sender<u64>,
}

impl Limit {
    fn new_inner(bps: Option<NonZeroU32>) -> Option<Arc<LimiterInstance>> {
        let bps = bps?;
        Some(Arc::new(LimiterInstance { limiter: RateLimiter::direct(Quota::per_second(bps)), burst: bps }))
    }

    fn new(bps: Option<NonZeroU32>) -> Self {
        use std::sync::atomic::AtomicU32;
        Self {
            limiter: ArcSwapOption::new(Self::new_inner(bps)),
            current_bps: AtomicU32::new(bps.map(|v| v.get()).unwrap_or(0)),
            changes: tokio::sync::watch::channel(0).0,
        }
    }

    async fn acquire(&self, size: NonZeroU32) -> crate::Result<()> {
        // Subscribe before reading the limiter so an update cannot be missed
        // between the load and the wait. A low-rate block can take hours, so
        // every pending acquisition must wake and use the new setting.
        let mut changed = self.changes.subscribe();
        let mut remaining = size.get();
        while remaining > 0 {
            let Some(rl) = self.limiter.load_full() else { break; };
            let step = remaining.min(rl.burst.get());
            tokio::select! {
                biased;
                result = changed.changed() => {
                    // The sender is owned by self and cannot be closed here.
                    if result.is_err() { break; }
                }
                result = rl.limiter.until_n_ready(NonZeroU32::new(step).unwrap()) => {
                    result?;
                    remaining -= step;
                }
            }
        }
        Ok(())
    }

    fn set(&self, limit: Option<NonZeroU32>) {
        use std::sync::atomic::Ordering;
        let new = Self::new_inner(limit);
        self.limiter.swap(new);
        self.current_bps
            .store(limit.map(|v| v.get()).unwrap_or(0), Ordering::Relaxed);
        self.changes.send_modify(|version| *version = version.wrapping_add(1));
    }

    fn get(&self) -> Option<NonZeroU32> {
        use std::sync::atomic::Ordering;
        NonZeroU32::new(self.current_bps.load(Ordering::Relaxed))
    }
}

pub struct Limits {
    down: Limit,
    up: Limit,
}

impl Limits {
    pub fn new(config: LimitsConfig) -> Self {
        Self {
            down: Limit::new(config.download_bps),
            up: Limit::new(config.upload_bps),
        }
    }

    pub async fn prepare_for_upload(&self, len: NonZeroU32) -> crate::Result<()> {
        self.up.acquire(len).await
    }

    pub async fn prepare_for_download(&self, len: NonZeroU32) -> crate::Result<()> {
        self.down.acquire(len).await
    }

    pub fn set_upload_bps(&self, bps: Option<NonZeroU32>) {
        self.up.set(bps);
    }

    pub fn set_download_bps(&self, bps: Option<NonZeroU32>) {
        self.down.set(bps);
    }

    pub fn get_upload_bps(&self) -> Option<NonZeroU32> {
        self.up.get()
    }

    pub fn get_download_bps(&self) -> Option<NonZeroU32> {
        self.down.get()
    }

    pub fn get_config(&self) -> LimitsConfig {
        LimitsConfig {
            upload_bps: self.get_upload_bps(),
            download_bps: self.get_download_bps(),
        }
    }
}
