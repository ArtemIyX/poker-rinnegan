//! Deterministic selective target traversal and committed pruning telemetry.
use crate::{DecisionKey, TrainError};
use rinnegan_cards::{Stream, StreamDomain};
use rinnegan_game::{Action, Phase, PublicState, Street};
use serde::{Deserialize, Serialize};

pub const CONTRACT: &str = "r3-prune-v1/prune-stream-v1/unit53-lt-0.05";
pub const EPOCH_PASSES: u64 = 96;
/// Full-pass diagnostics reserve at most this many exact action records per
/// logical chunk. Coverage receipts expose every truncated action count.
pub(crate) const FULL_TRACE_ACTION_LIMIT: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PruningConfig {
    pub threshold_bits: u64,
    pub warmup_epochs: u64,
    pub forced_interval_epochs: u64,
}

impl PruningConfig {
    pub fn threshold(self) -> f64 {
        f64::from_bits(self.threshold_bits)
    }

    pub fn validate(self) -> Result<(), TrainError> {
        if !self.threshold().is_finite()
            || self.threshold() >= 0.0
            || self.forced_interval_epochs == 0
            || self
                .warmup_epochs
                .checked_add(self.forced_interval_epochs)
                .is_none()
        {
            return Err(TrainError::Invalid("invalid pruning configuration"));
        }
        Ok(())
    }

    pub fn decision(self, seed: u64, pass: u64) -> Result<PassDecision, TrainError> {
        self.validate()?;
        let word = Stream::new(seed, pass, StreamDomain::Prune).next_u64();
        self.decision_with_random(pass, (word >> 11) < 450_359_962_737_050)
    }

    /// The scripted input supports exact schedule testing independently of RNG.
    pub fn decision_with_random(
        self,
        pass: u64,
        random_hit: bool,
    ) -> Result<PassDecision, TrainError> {
        self.validate()?;
        let epoch = pass / EPOCH_PASSES + 1;
        let mode = if epoch <= self.warmup_epochs {
            PruneMode::Warmup
        } else if (epoch - self.warmup_epochs).is_multiple_of(self.forced_interval_epochs)
            && pass % EPOCH_PASSES < 6
        {
            PruneMode::Forced
        } else if random_hit {
            PruneMode::Random
        } else {
            PruneMode::Selective
        };
        Ok(PassDecision { mode, random_hit })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PruneMode {
    Warmup,
    Forced,
    Random,
    Selective,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassDecision {
    pub mode: PruneMode,
    pub random_hit: bool,
}

#[derive(Clone, Copy)]
pub struct PruningEpoch {
    pub config: PruningConfig,
    first_pass: u64,
    modes: [PassDecision; EPOCH_PASSES as usize],
}

impl PruningEpoch {
    pub fn new(
        config: PruningConfig,
        seed: u64,
        first_pass: u64,
        epoch_passes: u64,
    ) -> Result<Self, TrainError> {
        config.validate()?;
        if epoch_passes != EPOCH_PASSES || !first_pass.is_multiple_of(EPOCH_PASSES) {
            return Err(TrainError::Invalid("invalid pruning epoch schedule"));
        }
        first_pass
            .checked_add(epoch_passes)
            .ok_or(TrainError::Numeric("pruning epoch boundary"))?;
        let mut modes = [PassDecision {
            mode: PruneMode::Warmup,
            random_hit: false,
        }; EPOCH_PASSES as usize];
        for (offset, mode) in modes.iter_mut().enumerate() {
            *mode = config.decision(seed, first_pass + offset as u64)?;
        }
        Ok(Self {
            config,
            first_pass,
            modes,
        })
    }
    pub fn decision(&self, pass: u64) -> Result<PassDecision, TrainError> {
        let offset = pass
            .checked_sub(self.first_pass)
            .ok_or(TrainError::Invalid("pruning pass outside epoch"))?;
        let offset = usize::try_from(offset)
            .map_err(|_| TrainError::Invalid("pruning pass outside epoch"))?;
        self.modes
            .get(offset)
            .copied()
            .ok_or(TrainError::Invalid("pruning pass outside epoch"))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PruningCounts {
    pub eligible: u64,
    pub skipped: u64,
    pub evaluated: u64,
    pub full_evaluated: u64,
    pub protected_unseen: u64,
    pub protected_uniform: u64,
    pub protected_river: u64,
    pub protected_mass: u64,
    pub protected_threshold: u64,
    pub protected_terminal: u64,
    pub protected_uncertain: u64,
}
impl PruningCounts {
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn checked_add(&mut self, other: Self) -> Result<(), TrainError> {
        for (a, b) in [
            (&mut self.eligible, other.eligible),
            (&mut self.skipped, other.skipped),
            (&mut self.evaluated, other.evaluated),
            (&mut self.full_evaluated, other.full_evaluated),
            (&mut self.protected_unseen, other.protected_unseen),
            (&mut self.protected_uniform, other.protected_uniform),
            (&mut self.protected_river, other.protected_river),
            (&mut self.protected_mass, other.protected_mass),
            (&mut self.protected_threshold, other.protected_threshold),
            (&mut self.protected_terminal, other.protected_terminal),
            (&mut self.protected_uncertain, other.protected_uncertain),
        ] {
            add(a, b)?;
        }
        Ok(())
    }

    pub(crate) fn validate(self, legal: u64, visits: u64, enabled: bool) -> Result<(), TrainError> {
        let protected = u128::from(self.protected_unseen)
            + u128::from(self.protected_uniform)
            + u128::from(self.protected_river)
            + u128::from(self.protected_mass)
            + u128::from(self.protected_threshold)
            + u128::from(self.protected_terminal)
            + u128::from(self.protected_uncertain);
        if (!enabled && !self.is_zero())
            || (enabled
                && (u128::from(self.evaluated) + u128::from(self.skipped) != u128::from(legal)
                    || u128::from(self.full_evaluated) + protected + u128::from(self.eligible)
                        != u128::from(legal)
                    || self.skipped > self.eligible
                    || self.evaluated < visits))
        {
            return Err(TrainError::Invalid("inconsistent pruning action counters"));
        }
        Ok(())
    }

    pub(crate) fn count(&mut self, reason: PruningReason, skipped: bool) -> Result<(), TrainError> {
        let counter = match reason {
            PruningReason::Eligible => &mut self.eligible,
            PruningReason::Unseen => &mut self.protected_unseen,
            PruningReason::Uniform => &mut self.protected_uniform,
            PruningReason::River => &mut self.protected_river,
            PruningReason::PositiveMass => &mut self.protected_mass,
            PruningReason::Threshold => &mut self.protected_threshold,
            PruningReason::ImmediateTerminal => &mut self.protected_terminal,
            PruningReason::Uncertain => &mut self.protected_uncertain,
            PruningReason::FullPass => {
                return Err(TrainError::Invalid("selective counter on full pass"));
            }
        };
        add(counter, 1)?;
        if skipped {
            add(&mut self.skipped, 1)
        } else {
            add(&mut self.evaluated, 1)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PruningPassCounts {
    pub warmup: [u64; 6],
    pub forced: [u64; 6],
    pub random_only: [u64; 6],
    pub selective: [u64; 6],
    pub forced_random_overlap: [u64; 6],
}
impl PruningPassCounts {
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
    pub(crate) fn record(&mut self, pass: u64, decision: PassDecision) -> Result<(), TrainError> {
        let seat = (pass % 6) as usize;
        let counter = match decision.mode {
            PruneMode::Warmup => &mut self.warmup,
            PruneMode::Forced => &mut self.forced,
            PruneMode::Random => &mut self.random_only,
            PruneMode::Selective => &mut self.selective,
        };
        add(&mut counter[seat], 1)?;
        if decision.mode == PruneMode::Forced && decision.random_hit {
            add(&mut self.forced_random_overlap[seat], 1)?;
        }
        Ok(())
    }
    pub(crate) fn checked_add(&mut self, other: Self) -> Result<(), TrainError> {
        for (a, b) in [
            (&mut self.warmup, other.warmup),
            (&mut self.forced, other.forced),
            (&mut self.random_only, other.random_only),
            (&mut self.selective, other.selective),
            (&mut self.forced_random_overlap, other.forced_random_overlap),
        ] {
            for (value, delta) in a.iter_mut().zip(b) {
                add(value, delta)?;
            }
        }
        Ok(())
    }
    pub(crate) fn validate(self, seat_passes: [u64; 6]) -> Result<(), TrainError> {
        if self.is_zero() {
            return Ok(());
        }
        for (seat, count) in seat_passes.into_iter().enumerate() {
            if u128::from(self.warmup[seat])
                + u128::from(self.forced[seat])
                + u128::from(self.random_only[seat])
                + u128::from(self.selective[seat])
                != u128::from(count)
                || self.forced_random_overlap[seat] > self.forced[seat]
            {
                return Err(TrainError::Invalid("inconsistent pruning pass counters"));
            }
        }
        Ok(())
    }
}

fn add(target: &mut u64, value: u64) -> Result<(), TrainError> {
    *target = target
        .checked_add(value)
        .ok_or(TrainError::Numeric("pruning counters"))?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PruningReason {
    Eligible,
    Unseen,
    Uniform,
    River,
    PositiveMass,
    Threshold,
    ImmediateTerminal,
    Uncertain,
    FullPass,
}

/// Cheap protection classification, before successor inspection.
pub fn classify(
    street: Street,
    defined: bool,
    uniform: bool,
    probability: f64,
    regret: f64,
    threshold: f64,
) -> PruningReason {
    if street == Street::River {
        PruningReason::River
    } else if !defined {
        PruningReason::Unseen
    } else if uniform {
        PruningReason::Uniform
    } else if probability != 0.0 {
        PruningReason::PositiveMass
    } else if !regret.is_finite() || !threshold.is_finite() {
        PruningReason::Uncertain
    } else if regret >= threshold {
        PruningReason::Threshold
    } else {
        PruningReason::Eligible
    }
}

/// Terminal arrival or immediate showdown settlement must remain evaluated.
pub fn inspect_successor(state: &PublicState) -> PruningReason {
    match &state.snapshot().phase {
        Phase::Terminal { .. } | Phase::Showdown => PruningReason::ImmediateTerminal,
        Phase::Betting { .. } | Phase::Chance { .. } => PruningReason::Eligible,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PruningExample {
    pub pass: u64,
    pub key: DecisionKey,
    pub action: Action,
    pub probability: f64,
    pub regret: f64,
    pub threshold: f64,
    pub reason: PruningReason,
    pub skipped: bool,
}

/// Exact coverage of one diagnostic full-pass target-action trace. When
/// recorded < evaluated, unmatched actions must be treated as censored.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct FullTraceCoverage {
    pub pass: u64,
    pub evaluated: u64,
    pub recorded: u64,
}

/// Absolute-pass gaps for each seat. Leading/trailing intervals are censored
/// by the supplied observation range; completed gaps are opportunity-to-opportunity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FullOpportunityGap {
    pub count: u64,
    pub max_completed_gap: Option<u64>,
    pub leading_censored_gap: u64,
    pub trailing_censored_gap: u64,
}

pub fn full_opportunity_gaps(
    config: PruningConfig,
    seed: u64,
    first_pass: u64,
    end_pass: u64,
) -> Result<[FullOpportunityGap; 6], TrainError> {
    config.validate()?;
    let span = end_pass
        .checked_sub(first_pass)
        .ok_or(TrainError::Invalid("inverted opportunity range"))?;
    let mut result = [FullOpportunityGap {
        leading_censored_gap: span,
        trailing_censored_gap: span,
        ..Default::default()
    }; 6];
    let mut last = [None; 6];
    for pass in first_pass..end_pass {
        if config.decision(seed, pass)?.mode == PruneMode::Selective {
            continue;
        }
        let seat = (pass % 6) as usize;
        let row = &mut result[seat];
        if let Some(previous) = last[seat] {
            let gap = pass - previous;
            row.max_completed_gap = Some(row.max_completed_gap.map_or(gap, |old| old.max(gap)));
        } else {
            row.leading_censored_gap = pass - first_pass;
        }
        last[seat] = Some(pass);
        add(&mut row.count, 1)?;
        row.trailing_censored_gap = end_pass - pass - 1;
    }
    Ok(result)
}

pub(crate) fn full_mask(width: usize) -> u8 {
    ((1u16 << width) - 1) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forced_block_is_absolute_and_balanced() {
        let config = PruningConfig {
            threshold_bits: (-1.0f64).to_bits(),
            warmup_epochs: 96,
            forced_interval_epochs: 16,
        };
        let start = 111 * 96;
        for pass in start - 6..start + 96 {
            let mode = config.decision_with_random(pass, false).unwrap().mode;
            assert_eq!(
                mode == PruneMode::Forced,
                (start..start + 6).contains(&pass)
            );
        }
        let epoch = PruningEpoch::new(config, 17, start, 96).unwrap();
        for offset in 0..96 {
            assert_eq!(
                epoch.decision(start + offset).unwrap(),
                config.decision(17, start + offset).unwrap()
            );
        }
    }
    #[test]
    fn opportunity_gaps_use_absolute_passes_and_censor_edges() {
        let config = PruningConfig {
            threshold_bits: (-1.0f64).to_bits(),
            warmup_epochs: 96,
            forced_interval_epochs: 16,
        };
        let gaps = full_opportunity_gaps(config, 17, 0, 96).unwrap();
        for (seat, row) in gaps.into_iter().enumerate() {
            assert_eq!(row.count, 16);
            assert_eq!(row.max_completed_gap, Some(6));
            assert_eq!(row.leading_censored_gap, seat as u64);
            assert_eq!(row.trailing_censored_gap, 5 - seat as u64);
        }
    }

    #[test]
    fn protections_and_equality() {
        let threshold = -100.0;
        for (street, defined, uniform, p, r, expected) in [
            (
                Street::River,
                true,
                false,
                0.0,
                -1000.0,
                PruningReason::River,
            ),
            (
                Street::Turn,
                false,
                false,
                0.0,
                -1000.0,
                PruningReason::Unseen,
            ),
            (
                Street::Turn,
                true,
                true,
                0.0,
                -1000.0,
                PruningReason::Uniform,
            ),
            (
                Street::Turn,
                true,
                false,
                f64::MIN_POSITIVE,
                -1000.0,
                PruningReason::PositiveMass,
            ),
            (
                Street::Turn,
                true,
                false,
                0.0,
                -100.0,
                PruningReason::Threshold,
            ),
            (
                Street::Turn,
                true,
                false,
                0.0,
                -100.0001,
                PruningReason::Eligible,
            ),
        ] {
            assert_eq!(
                classify(street, defined, uniform, p, r, threshold),
                expected
            );
        }
    }
}
