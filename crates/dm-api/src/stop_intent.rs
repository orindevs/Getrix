//! Stop-intent arbitration for a single running transfer.
//!
//! This primitive does not signal an engine or persist a download. Its caller
//! must serialize requests and engine confirmation with the lifecycle state.
//! The download manager serializes it with the store and run-control locks.

/// A requested reason for stopping the current engine run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopIntent {
    /// A schedule window closed.
    SchedulerPause,
    /// A user explicitly requested a resumable pause.
    UserPause,
    /// A user explicitly requested cancellation.
    UserCancel,
}

/// Pending stop intent for one engine run. A new run starts with no intent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StopIntentState(Option<StopIntent>);

impl StopIntentState {
    /// Return the latest effective stop request, if any.
    pub fn current(&self) -> Option<StopIntent> {
        self.0
    }

    /// Whether a closed schedule can install a new stop request. An existing
    /// scheduler request is not retried, and explicit user actions always win.
    pub fn can_request_scheduler_pause(&self, schedule_allows_start: bool) -> bool {
        !schedule_allows_start && self.0.is_none()
    }

    /// Atomically inspect and record a boundary stop while the caller holds
    /// its lifecycle lock. Returns true only for a newly installed intent.
    /// This primitive neither signals an engine nor enables boundary stops.
    pub fn request_scheduler_pause_if_closed(&mut self, schedule_allows_start: bool) -> bool {
        if !self.can_request_scheduler_pause(schedule_allows_start) {
            return false;
        }
        self.0 = Some(StopIntent::SchedulerPause);
        true
    }

    /// Request a schedule pause. It cannot override a user request.
    pub fn request_scheduler_pause(&mut self) {
        if self.0.is_none() {
            self.0 = Some(StopIntent::SchedulerPause);
        }
    }

    /// Request a user pause. The most recent explicit user request wins.
    pub fn request_user_pause(&mut self) {
        self.0 = Some(StopIntent::UserPause);
    }

    /// Request a user cancellation. The most recent explicit user request wins.
    pub fn request_user_cancel(&mut self) {
        self.0 = Some(StopIntent::UserCancel);
    }
}
