//! Absolute committed-boundary scheduling for independently budgeted averaging.
use serde::{Deserialize, Serialize};

use crate::{TrainError, policy::AveragePolicyMode};

/// Invocation request. The warmup end is an absolute committed pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AverageSchedule {
    pub mode: AveragePolicyMode,
    pub warmup_end: Option<u64>,
    pub first_boundary: u64,
    pub interval: u64,
    pub sample_count: u64,
}

/// Immutable window, independent of checkpoint cadence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AverageWindow {
    pub mode: AveragePolicyMode,
    pub start: u64,
    pub warmup_end: u64,
    pub first_boundary: u64,
    pub interval: u64,
    pub sample_count: u64,
}

impl AverageSchedule {
    pub fn open(
        self,
        start: u64,
        epoch_passes: u64,
        horizon: u64,
    ) -> Result<AverageWindow, TrainError> {
        let window = AverageWindow {
            mode: self.mode,
            start,
            warmup_end: self.warmup_end.unwrap_or(start),
            first_boundary: self.first_boundary,
            interval: self.interval,
            sample_count: self.sample_count,
        };
        window.validate(epoch_passes, horizon)?;
        Ok(window)
    }
}

impl AverageWindow {
    pub fn validate(self, epoch_passes: u64, horizon: u64) -> Result<(), TrainError> {
        if epoch_passes == 0
            || self.sample_count == 0
            || self.sample_count > (1u64 << 53)
            || self.interval == 0
            || self.warmup_end < self.start
            || self.first_boundary <= self.warmup_end
            || [
                self.start,
                self.warmup_end,
                self.first_boundary,
                self.interval,
            ]
            .iter()
            .any(|pass| !pass.is_multiple_of(epoch_passes))
            || self.boundary(self.sample_count - 1)? > horizon
        {
            return Err(TrainError::Invalid("invalid averaging window schedule"));
        }
        Ok(())
    }

    pub fn boundary(self, index: u64) -> Result<u64, TrainError> {
        if index >= self.sample_count {
            return Err(TrainError::Invalid("averaging sample index"));
        }
        index
            .checked_mul(self.interval)
            .and_then(|offset| self.first_boundary.checked_add(offset))
            .ok_or(TrainError::Invalid("averaging schedule overflow"))
    }

    pub fn next_due(self, completed: u64) -> Result<Option<u64>, TrainError> {
        if completed == self.sample_count {
            Ok(None)
        } else {
            self.boundary(completed).map(Some)
        }
    }

    pub fn completed_at(self, committed: u64) -> Result<u64, TrainError> {
        if committed < self.start || self.interval == 0 {
            return Err(TrainError::Invalid("averaging committed boundary"));
        }
        if committed < self.first_boundary {
            return Ok(0);
        }
        Ok(((committed - self.first_boundary) / self.interval)
            .saturating_add(1)
            .min(self.sample_count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_absolute_schedule() {
        let schedule = AverageSchedule {
            mode: AveragePolicyMode::Combined,
            warmup_end: Some(0),
            first_boundary: 96,
            interval: 96,
            sample_count: 3,
        };
        let window = schedule.open(0, 96, 288).unwrap();
        assert_eq!(window.next_due(0).unwrap(), Some(96));
        assert_eq!(window.completed_at(192).unwrap(), 2);
        assert_eq!(window.next_due(2).unwrap(), Some(288));
        assert_eq!(window.next_due(3).unwrap(), None);
        assert!(schedule.open(96, 96, 384).is_err());
        assert!(schedule.open(0, 384, 288).is_err());
        assert!(schedule.open(0, 96, 192).is_err());
        let overflow = AverageSchedule {
            sample_count: u64::MAX,
            ..schedule
        };
        assert!(overflow.open(0, 96, u64::MAX).is_err());
    }
}
