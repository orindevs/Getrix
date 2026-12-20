//! Weekly schedule calculations. Times are local wall-clock minutes from
//! Monday 00:00; the caller is responsible for clock and timezone handling.
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Minutes in a seven-day week.
pub const MINUTES_PER_WEEK: u16 = 7 * 24 * 60;

/// Half-open interval, optionally wrapping across the end of a week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklyWindow {
    /// First minute of the interval.
    pub start: u16,
    /// Length from one minute to a full week.
    pub duration: u16,
}

/// Invalid time or duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ScheduleError {
    #[error("minute of week must be in 0..10080")]
    InvalidMinute,
    #[error("window duration must be in 1..=10080 minutes")]
    InvalidDuration,
}
impl WeeklyWindow {
    /// Validates and creates a window.
    pub fn new(start: u16, duration: u16) -> Result<Self, ScheduleError> {
        let window = Self { start, duration };
        window.validate()?;
        Ok(window)
    }
    /// Validates even when constructed through deserialization.
    pub fn validate(&self) -> Result<(), ScheduleError> {
        if self.start >= MINUTES_PER_WEEK {
            return Err(ScheduleError::InvalidMinute);
        }
        if self.duration == 0 || self.duration > MINUTES_PER_WEEK {
            return Err(ScheduleError::InvalidDuration);
        }
        Ok(())
    }
    /// Tests membership, excluding the end minute.
    pub fn contains(&self, minute: u16) -> Result<bool, ScheduleError> {
        self.validate()?;
        if minute >= MINUTES_PER_WEEK {
            return Err(ScheduleError::InvalidMinute);
        }
        let offset = (u32::from(minute) + u32::from(MINUTES_PER_WEEK) - u32::from(self.start))
            % u32::from(MINUTES_PER_WEEK);
        Ok(offset < u32::from(self.duration))
    }
    /// Tests overlap; adjacent windows do not overlap.
    pub fn overlaps(&self, other: &Self) -> Result<bool, ScheduleError> {
        self.validate()?;
        other.validate()?;
        Ok(self.contains(other.start)? || other.contains(self.start)?)
    }
}
