//! Shared, dynamically adjustable bandwidth budget for future global and
//! queue profiles. The aggregate budget is shared by direct-download workers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const BURST_BYTES: f64 = 64.0 * 1024.0;
const CANCEL_POLL: Duration = Duration::from_millis(50);

#[derive(Debug)]
struct State {
    rate: u64,
    tokens: f64,
    last: Instant,
}

impl State {
    fn refill(&mut self, now: Instant) {
        if self.rate > 0 {
            self.tokens = (self.tokens
                + now.duration_since(self.last).as_secs_f64() * self.rate as f64)
                .min(BURST_BYTES);
        }
        self.last = now;
    }
}

/// A bytes-per-second budget shared by any number of worker threads.
///
/// Rate zero means unlimited. Credit starts at zero and is capped to 64 KiB.
/// A cancelled partial reservation is not refunded; this is conservative and
/// avoids a burst when other workers are waiting. Cancellation is checked at
/// most every 50 ms while waiting, and changing the rate wakes waiters.
#[derive(Debug)]
pub struct BandwidthBudget {
    state: Mutex<State>,
    changed: Condvar,
}

impl BandwidthBudget {
    /// Creates a budget in bytes per second; zero means unlimited.
    pub fn new(rate_bps: u64) -> Self {
        Self {
            state: Mutex::new(State {
                rate: rate_bps,
                tokens: 0.0,
                last: Instant::now(),
            }),
            changed: Condvar::new(),
        }
    }

    /// Sets a new rate and wakes every waiting worker.
    pub fn set_rate(&self, rate_bps: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.refill(Instant::now());
        if state.rate == 0 || rate_bps == 0 {
            state.tokens = 0.0;
        }
        state.rate = rate_bps;
        self.changed.notify_all();
    }

    /// Acquires `bytes` of budget, or returns false if cancelled. An unlimited
    /// budget returns immediately unless cancellation has already been set.
    pub fn acquire(&self, bytes: u64, cancelled: &AtomicBool) -> bool {
        self.acquire_until(bytes, || cancelled.load(Ordering::SeqCst))
    }

    /// Asynchronously reserve from the same aggregate budget as synchronous
    /// workers. Dropping the future cancels the wait; already spent partial
    /// credit is deliberately not refunded. Rate changes are observed within
    /// 50 ms. This limits charged payload, not protocol overhead.
    pub async fn acquire_async(&self, bytes: u64) {
        let mut remaining = bytes as f64;
        loop {
            let delay = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if remaining <= 0.0 || state.rate == 0 {
                    return;
                }
                state.refill(Instant::now());
                let spend = remaining.min(state.tokens);
                remaining -= spend;
                state.tokens -= spend;
                if remaining <= 0.0 {
                    return;
                }
                Duration::from_secs_f64(
                    (remaining / state.rate as f64).min(CANCEL_POLL.as_secs_f64()),
                )
            };
            tokio::time::sleep(delay).await;
        }
    }

    /// Acquires budget while checking a caller-supplied abort condition.
    /// The condition must be quick and must not attempt to lock this budget.
    pub fn acquire_until(&self, bytes: u64, should_stop: impl Fn() -> bool) -> bool {
        let mut remaining = bytes as f64;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if should_stop() {
                return false;
            }
            if remaining <= 0.0 || state.rate == 0 {
                return true;
            }
            state.refill(Instant::now());
            let spend = remaining.min(state.tokens);
            remaining -= spend;
            state.tokens -= spend;
            if remaining <= 0.0 {
                return true;
            }
            let next = Duration::from_secs_f64(
                (remaining / state.rate as f64).min(CANCEL_POLL.as_secs_f64()),
            );
            let (next_state, _) = self
                .changed
                .wait_timeout(state, next)
                .unwrap_or_else(|e| e.into_inner());
            state = next_state;
        }
    }
}
