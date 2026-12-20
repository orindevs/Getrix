//! Dynamic split planner (docs/10 §2): leases fixed-size byte ranges from
//! a shared queue; workers steal/extend by splitting the tail of the
//! largest remaining ranges. Invariants are property-tested: the union of
//! leased + pending ranges is always an exact cover of the file.

use crate::Segment;
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

/// Default lease size: 4 MiB (docs/10 §2).
pub const LEASE_SIZE: u64 = 4 * 1024 * 1024;
/// Lease size for files larger than 1 GiB: 8 MiB (docs/10 §2).
pub const LEASE_SIZE_LARGE: u64 = 8 * 1024 * 1024;
/// Minimum split size: 256 KiB (docs/10 §2).
pub const MIN_SPLIT: u64 = 256 * 1024;

/// Picks the lease size for a file of `total` bytes.
pub fn lease_size(total: u64) -> u64 {
    if total > 1024 * 1024 * 1024 {
        LEASE_SIZE_LARGE
    } else {
        LEASE_SIZE
    }
}

/// Thread-safe work queue of pending ranges plus in-flight leases.
/// Workers `take` a range, download it, and either `finish` it (bytes are
/// durably written) or `return_range` it on failure. `split_tail` lets an
/// idle worker steal the tail of a large pending range.
pub struct Planner {
    inner: Mutex<PlannerInner>,
}

struct PlannerInner {
    pending: VecDeque<Segment>,
    /// Ranges currently being downloaded (start -> segment).
    in_flight: Vec<Segment>,
    /// Total bytes durably written so far (finished ranges).
    done_bytes: u64,
}

/// Validates and normalises resume ranges (C04): drops inverted/empty and
/// out-of-bounds ranges, clips to `total`, sorts and merges overlaps so
/// `done_bytes` can never double-count and no hole can hide inside a
/// claimed-complete range. Returns `None` if any range was malformed
/// beyond clipping (inverted or starting past `total`), signalling the
/// caller to discard resume state entirely.
pub fn validate_completed(completed: &[Segment], total: u64) -> Option<Vec<Segment>> {
    let mut ranges: Vec<Segment> = Vec::with_capacity(completed.len());
    for c in completed {
        if c.start >= c.end || c.start > total {
            return None;
        }
        ranges.push(Segment {
            start: c.start,
            end: c.end.min(total),
        });
    }
    ranges.sort_by_key(|s| s.start);
    let mut merged: Vec<Segment> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => {
                last.end = last.end.max(r.end);
            }
            _ => merged.push(r),
        }
    }
    Some(merged)
}

impl Planner {
    fn lock(&self) -> MutexGuard<'_, PlannerInner> {
        // A panic elsewhere must not poison every worker (C49); planner
        // state stays structurally consistent across our operations.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Creates a planner covering `[0, total)` with the given lease size,
    /// skipping ranges already completed (resume): `completed` segments
    /// are counted as done and never re-leased.
    pub fn new(total: u64, lease: u64, completed: &[Segment]) -> Self {
        // lease=0 would loop forever in push_ranges (C31).
        let lease = lease.max(1);
        // Defence in depth: even unvalidated caller input cannot create
        // holes or double-counted done bytes (C04).
        let completed = validate_completed(completed, total).unwrap_or_default();
        let mut pending: VecDeque<Segment> = VecDeque::new();
        let mut done_bytes: u64 = 0;
        let mut cursor = 0u64;
        for c in &completed {
            if c.start > cursor {
                push_ranges(&mut pending, cursor, c.start, lease);
            }
            done_bytes += c.received();
            cursor = cursor.max(c.end);
        }
        if cursor < total {
            push_ranges(&mut pending, cursor, total, lease);
        }
        Self {
            inner: Mutex::new(PlannerInner {
                pending,
                in_flight: Vec::new(),
                done_bytes,
            }),
        }
    }

    /// Takes the next pending range (front of queue), marking it in-flight.
    pub fn take(&self) -> Option<Segment> {
        let mut g = self.lock();
        let seg = g.pending.pop_front()?;
        g.in_flight.push(seg);
        Some(seg)
    }

    /// Marks a segment finished: removes it from in-flight and credits its
    /// bytes to the done counter.
    pub fn finish(&self, seg: &Segment) {
        let mut g = self.lock();
        if let Some(pos) = g
            .in_flight
            .iter()
            .position(|s| s.start == seg.start && s.end == seg.end)
        {
            g.in_flight.remove(pos);
            g.done_bytes += seg.received();
        }
    }

    /// Returns an unfinished range to the back of the queue for retry.
    /// No-op when the segment is not in-flight, so a double return cannot
    /// lease the same range twice (C31). Back-of-queue placement stops a
    /// just-replaced slow worker immediately re-taking the same lease (C17).
    pub fn return_range(&self, seg: Segment) {
        let mut g = self.lock();
        if let Some(pos) = g
            .in_flight
            .iter()
            .position(|s| s.start == seg.start && s.end == seg.end)
        {
            g.in_flight.remove(pos);
            g.pending.push_back(seg);
        }
    }

    /// Splits the largest pending range and returns its tail half for an
    /// idle worker, if the range is at least `2 * MIN_SPLIT`. The head
    /// stays pending. Returns `None` when nothing is splittable.
    pub fn split_tail(&self) -> Option<Segment> {
        let mut g = self.lock();
        let (idx, _) = g
            .pending
            .iter()
            .enumerate()
            .max_by_key(|(_, s)| s.end.saturating_sub(s.start))?;
        let big = g.pending[idx];
        let len = big.end.saturating_sub(big.start);
        if len < 2 * MIN_SPLIT {
            return None;
        }
        let mid = big.start + len / 2;
        let tail = Segment {
            start: mid,
            end: big.end,
        };
        g.pending[idx].end = mid;
        g.in_flight.push(tail);
        Some(tail)
    }

    /// Bytes durably written so far (finished ranges only).
    pub fn done_bytes(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .done_bytes
    }

    /// Snapshot of all segments (pending + in-flight + finished accounting)
    /// used by tests to verify the exact-cover invariant. Finished ranges
    /// are not retained; tests use fresh planners.
    pub fn snapshot(&self) -> Vec<Segment> {
        let g = self.lock();
        let mut all = g.pending.iter().copied().collect::<Vec<_>>();
        all.extend(g.in_flight.iter().copied());
        all
    }

    /// True when no pending and no in-flight ranges remain.
    pub fn is_complete(&self) -> bool {
        let g = self.lock();
        g.pending.is_empty() && g.in_flight.is_empty()
    }
}

fn push_ranges(q: &mut VecDeque<Segment>, from: u64, to: u64, lease: u64) {
    let mut s = from;
    while s < to {
        let e = s.saturating_add(lease.max(1)).min(to);
        q.push_back(Segment { start: s, end: e });
        s = e;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: u64, end: u64) -> Segment {
        Segment { start, end }
    }

    #[test]
    fn zero_lease_terminates() {
        let planner = Planner::new(1000, 0, &[]);
        assert!(!planner.is_complete());
        assert_eq!(planner.take(), Some(seg(0, 1)));
    }

    #[test]
    fn inverted_completed_cannot_hide_hole() {
        // C04 example: [{600,500}] of 1000 must not complete with a hole.
        assert!(validate_completed(&[seg(600, 500)], 1000).is_none());
        let planner = Planner::new(1000, 100, &[seg(600, 500)]);
        let mut covered = 0;
        while let Some(s) = planner.take() {
            covered += s.received();
            planner.finish(&s);
        }
        assert_eq!(covered, 1000);
        assert_eq!(planner.done_bytes(), 1000);
    }

    #[test]
    fn overlapping_and_beyond_total_merged_and_clipped() {
        let merged = validate_completed(&[seg(0, 600), seg(500, 1200)], 1000).unwrap();
        assert_eq!(merged, vec![seg(0, 1000)]);
        let planner = Planner::new(1000, 100, &[seg(0, 600), seg(500, 900)]);
        assert_eq!(planner.done_bytes(), 900);
    }

    #[test]
    fn double_return_is_noop() {
        let planner = Planner::new(1000, 1000, &[]);
        let s = planner.take().unwrap();
        planner.return_range(s);
        planner.return_range(s);
        assert_eq!(planner.snapshot().len(), 1);
    }
}
