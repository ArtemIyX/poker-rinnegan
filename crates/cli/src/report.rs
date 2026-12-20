//! Verification of the pilot receipt and attribution of observed cycle changes.
use serde::{Deserialize, Serialize};

use crate::config::ConfigError;

pub const PILOT_PASSES: u64 = 100_032;
pub const PILOT_EPOCHS: u64 = 1042;
pub const PILOT_SAVES: [u64; 5] = [24_000, 48_000, 72_000, 96_000, PILOT_PASSES];

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedSave {
    pub next_pass: u64,
    pub trainer_generation: u64,
    pub logical_digest: String,
    pub verified: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PilotReceipt {
    pub next_pass: u64,
    pub committed_epochs: u64,
    pub seat_passes: [u64; 6],
    pub completed_passes: u64,
    pub missing_passes: u64,
    pub duplicate_passes: u64,
    pub dropped_updates: u64,
    pub live_digest: String,
    pub restored_digest: String,
    pub read_only_restore: bool,
    pub saves: Vec<VerifiedSave>,
}

fn digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Validate the completed logical pilot evidence. Host qualification and
/// actual save/restore receipts must be established independently.
pub fn verify_pilot(receipt: &PilotReceipt) -> Result<(), ConfigError> {
    if receipt.next_pass != PILOT_PASSES
        || receipt.committed_epochs != PILOT_EPOCHS
        || receipt.seat_passes != [PILOT_PASSES / 6; 6]
        || receipt.completed_passes != PILOT_PASSES
        || receipt.missing_passes != 0
        || receipt.duplicate_passes != 0
        || receipt.dropped_updates != 0
        || !digest_valid(&receipt.live_digest)
        || receipt.live_digest != receipt.restored_digest
        || !receipt.read_only_restore
        || receipt.saves.len() != PILOT_SAVES.len()
    {
        return Err(ConfigError::invalid(
            "incomplete or inconsistent local12 pilot evidence",
        ));
    }
    for (save, pass) in receipt.saves.iter().zip(PILOT_SAVES) {
        if save.next_pass != pass
            || save.trainer_generation != pass / 96
            || !save.verified
            || !digest_valid(&save.logical_digest)
        {
            return Err(ConfigError::invalid(
                "pilot checkpoint evidence is incomplete or inconsistent",
            ));
        }
    }
    if receipt
        .saves
        .last()
        .expect("five verified saves")
        .logical_digest
        != receipt.live_digest
    {
        return Err(ConfigError::invalid(
            "pilot final checkpoint and live state differ",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CycleSample {
    pub traversal_nanos: u64,
    pub reduction_nanos: u64,
    pub commit_nanos: u64,
    pub checkpoint_nanos: u64,
    pub verification_nanos: u64,
    pub other_nanos: u64,
}

impl CycleSample {
    fn total(self) -> u128 {
        [
            self.traversal_nanos,
            self.reduction_nanos,
            self.commit_nanos,
            self.checkpoint_nanos,
            self.verification_nanos,
            self.other_nanos,
        ]
        .into_iter()
        .map(u128::from)
        .sum()
    }
    fn persistence(self) -> u128 {
        u128::from(self.checkpoint_nanos) + u128::from(self.verification_nanos)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CycleCause {
    NoGrowth,
    Persistence,
    Traversal,
    OtherOrMixed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct CycleReport {
    pub before: CycleSample,
    pub after: CycleSample,
    pub before_total_nanos: u128,
    pub after_total_nanos: u128,
    pub cause: CycleCause,
}

pub fn cycle_growth(before: CycleSample, after: CycleSample) -> CycleReport {
    let before_total_nanos = before.total();
    let after_total_nanos = after.total();
    let cause = if after_total_nanos <= before_total_nanos {
        CycleCause::NoGrowth
    } else {
        let growth = after_total_nanos - before_total_nanos;
        let traversal_increase =
            u128::from(after.traversal_nanos.saturating_sub(before.traversal_nanos));
        let persistence_increase = after.persistence().saturating_sub(before.persistence());
        let traversal_change = u128::from(after.traversal_nanos.abs_diff(before.traversal_nanos));
        // Stable traversal (at most five percent variation), with persistence
        // accounting for the complete observed cycle growth.
        if traversal_change * 20 <= u128::from(before.traversal_nanos)
            && persistence_increase >= growth
        {
            CycleCause::Persistence
        } else if traversal_increase >= growth {
            CycleCause::Traversal
        } else {
            CycleCause::OtherOrMixed
        }
    };
    CycleReport {
        before,
        after,
        before_total_nanos,
        after_total_nanos,
        cause,
    }
}
