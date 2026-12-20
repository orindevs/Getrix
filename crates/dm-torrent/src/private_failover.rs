//! Experimental, non-integrated private-tracker failover state machine.
//!
//! This is not yet connected to librqbit and does not disconnect peers or
//! perform tracker announces. A caller must serialize it with peer creation,
//! stop accepting old peers before drainage, verify that *all* old peer work
//! and queued discoveries are gone, and tag callbacks with a unique run ID
//! plus the returned generation. The optional peer reservation set must cover
//! every active/pending session; an external drain proof is still required.
//! Never enable private failover based on this helper alone; cross-run fencing
//! and protocol behavior remain unverified.
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackerEpoch {
    pub tracker: usize,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Active(TrackerEpoch),
    Draining { previous: TrackerEpoch, next: usize },
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailoverError {
    InvalidTracker,
    WrongState,
    StaleGeneration,
    PeerDrainUnconfirmed,
    GenerationExhausted,
    PeerLimit,
    DuplicatePeer,
    UnknownPeer,
}

/// One private torrent run; external synchronization is required.
pub struct PrivateFailover {
    tracker_count: usize,
    state: State,
    peers: HashSet<u64>,
}
impl PrivateFailover {
    pub fn new(tracker_count: usize, first: usize) -> Result<Self, FailoverError> {
        if tracker_count == 0 || tracker_count > 64 || first >= tracker_count {
            return Err(FailoverError::InvalidTracker);
        }
        Ok(Self {
            tracker_count,
            state: State::Active(TrackerEpoch {
                tracker: first,
                generation: 1,
            }),
            peers: HashSet::new(),
        })
    }
    /// Only peer discoveries tagged with the active tracker and generation
    /// are eligible; all discoveries are denied during draining and closure.
    pub fn permits_peer(&self, origin: TrackerEpoch) -> bool {
        matches!(self.state, State::Active(active) if active == origin)
    }
    pub fn current(&self) -> Option<TrackerEpoch> {
        match self.state {
            State::Active(active) => Some(active),
            _ => None,
        }
    }
    /// Reserve an opaque unique peer-operation ID before scheduling or opening
    /// work. All registration and drainage must share the same external lock.
    pub fn register_peer(&mut self, epoch: TrackerEpoch, id: u64) -> Result<(), FailoverError> {
        if !self.permits_peer(epoch) {
            return Err(FailoverError::StaleGeneration);
        }
        if self.peers.contains(&id) {
            return Err(FailoverError::DuplicatePeer);
        }
        if self.peers.len() >= 4096 {
            return Err(FailoverError::PeerLimit);
        }
        self.peers.insert(id);
        Ok(())
    }
    /// Release only after the associated peer operation has completely exited.
    pub fn release_peer(&mut self, epoch: TrackerEpoch, id: u64) -> Result<(), FailoverError> {
        let expected = match self.state {
            State::Active(active) => active,
            State::Draining { previous, .. } => previous,
            State::Closed => return Err(FailoverError::WrongState),
        };
        if epoch != expected {
            return Err(FailoverError::StaleGeneration);
        }
        if !self.peers.remove(&id) {
            return Err(FailoverError::UnknownPeer);
        }
        Ok(())
    }
    /// Fence the current generation before initiating disconnection. This is
    /// idempotent only in the sense that subsequent calls fail closed.
    pub fn begin_failover(&mut self, old: TrackerEpoch, next: usize) -> Result<(), FailoverError> {
        if next >= self.tracker_count || next == old.tracker {
            return Err(FailoverError::InvalidTracker);
        }
        match self.state {
            State::Active(active) if active == old => {
                self.state = State::Draining {
                    previous: active,
                    next,
                };
                Ok(())
            }
            State::Active(_) => Err(FailoverError::StaleGeneration),
            _ => Err(FailoverError::WrongState),
        }
    }
    /// The caller must independently prove the old generation is drained;
    /// mere tracker failure, cancellation request, or timeout is insufficient.
    pub fn finish_drain(
        &mut self,
        old: TrackerEpoch,
        drained: bool,
    ) -> Result<TrackerEpoch, FailoverError> {
        let State::Draining { previous, next } = self.state else {
            return Err(FailoverError::WrongState);
        };
        if previous != old {
            return Err(FailoverError::StaleGeneration);
        }
        if !drained || !self.peers.is_empty() {
            return Err(FailoverError::PeerDrainUnconfirmed);
        }
        let generation = previous
            .generation
            .checked_add(1)
            .ok_or(FailoverError::GenerationExhausted)?;
        let active = TrackerEpoch {
            tracker: next,
            generation,
        };
        self.state = State::Active(active);
        Ok(active)
    }
    /// Terminal. In-flight callbacks cannot re-enable the old generation.
    pub fn close(&mut self) {
        self.state = State::Closed;
    }
}
