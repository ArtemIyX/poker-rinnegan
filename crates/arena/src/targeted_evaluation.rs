//! M19 held-out corpus and paired coverage statistics.
use rinnegan_cards::deal;
use rinnegan_game::ValidatedRules;
use serde::{Deserialize, Serialize};

use crate::{
    LookupError,
    bootstrap::{BOOTSTRAP_RESAMPLES, SplitMix64},
    coverage_progression::{CorpusStratum, SupplementalHand, supplemental_hand_with_seeds},
};

pub const VERSION: &str = "m19-targeted-v1";
pub const HANDS_PER_STRATUM: u64 = 256;
pub const BOOTSTRAP_SEED: u64 = 190005;
pub const DECK_SEED: u64 = 190003;
pub const ACTION_SEED: u64 = 190004;
pub const MAX_EPOCHS: u64 = 125;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorpusRecord {
    pub version: String,
    pub batch: u8,
    pub deal_blake3: String,
    pub hand: SupplementalHand,
}

pub fn seed(batch: u8, stratum: CorpusStratum, component: u64) -> Result<u64, LookupError> {
    if !(1..=2).contains(&batch) {
        return Err(LookupError::Invalid("invalid M19 batch"));
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(VERSION.as_bytes());
    hasher.update(&(190000 + u64::from(batch)).to_le_bytes());
    hasher.update(&component.to_le_bytes());
    hasher.update(&[stratum as u8]);
    let hash = hasher.finalize();
    Ok(u64::from_le_bytes(hash.as_bytes()[..8].try_into().unwrap()))
}

pub fn corpus_record(
    rules: &ValidatedRules,
    batch: u8,
    stratum: CorpusStratum,
    hand: u64,
) -> Result<CorpusRecord, LookupError> {
    if hand >= HANDS_PER_STRATUM {
        return Err(LookupError::Capacity);
    }
    let deck_seed = seed(batch, stratum, DECK_SEED)?;
    let action_seed = seed(batch, stratum, ACTION_SEED)?;
    Ok(CorpusRecord {
        version: VERSION.to_owned(),
        batch,
        deal_blake3: blake3::hash(&deal(deck_seed, hand).canonical_bytes())
            .to_hex()
            .to_string(),
        hand: supplemental_hand_with_seeds(
            rules,
            stratum,
            hand,
            VERSION,
            (deck_seed, action_seed),
        )?,
    })
}

/// Eligible nonforced turn and river decisions, paired within one whole hand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandCoverage {
    pub eligible: u64,
    pub control_exact: u64,
    pub treatment_exact: u64,
}

fn gain(hands: impl IntoIterator<Item = HandCoverage>) -> Option<f64> {
    let (mut eligible, mut control, mut treatment) = (0_u64, 0_u64, 0_u64);
    for hand in hands {
        if hand.control_exact > hand.eligible || hand.treatment_exact > hand.eligible {
            return None;
        }
        eligible = eligible.checked_add(hand.eligible)?;
        control = control.checked_add(hand.control_exact)?;
        treatment = treatment.checked_add(hand.treatment_exact)?;
    }
    (eligible > 0).then(|| (treatment as f64 - control as f64) * 100.0 / eligible as f64)
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Interval {
    pub estimate_pp: f64,
    pub lower_pp: f64,
    pub upper_pp: f64,
}

/// Eight strata in batch-major order. Every draw retains the hand's full
/// denominator, including zero-decision hands. Invalid or undefined draws
/// invalidate the interval.
pub fn paired_coverage_interval(strata: &[Vec<HandCoverage>]) -> Option<Interval> {
    if strata.len() != 8
        || strata
            .iter()
            .any(|stratum| stratum.len() != HANDS_PER_STRATUM as usize)
    {
        return None;
    }
    let estimate_pp = gain(strata.iter().flatten().copied())?;
    let mut rng = SplitMix64(BOOTSTRAP_SEED);
    let mut samples = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    let mut resample = Vec::with_capacity(8 * HANDS_PER_STRATUM as usize);
    for _ in 0..BOOTSTRAP_RESAMPLES {
        resample.clear();
        for stratum in strata {
            for _ in 0..stratum.len() {
                resample.push(stratum[rng.index(stratum.len())]);
            }
        }
        samples.push(gain(resample.iter().copied())?);
    }
    samples.sort_by(f64::total_cmp);
    let percentile = |numerator: usize| {
        let index = (samples.len() - 1) * numerator;
        let lower = index / 40;
        let fraction = (index % 40) as f64 / 40.0;
        samples[lower] + fraction * (samples[lower + 1] - samples[lower])
    };
    Some(Interval {
        estimate_pp,
        lower_pp: percentile(1),
        upper_pp: percentile(39),
    })
}

pub fn equal_work(control: u64, treatment: u64) -> bool {
    control > 0 && u128::from(control.abs_diff(treatment)) * 100 <= u128::from(control)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionEvidence {
    pub trigger_pass: bool,
    pub checks_pass: bool,
    pub equal_work: bool,
    pub interval: Option<Interval>,
    pub nonpassive_gain_pp: [Option<f64>; 2],
    pub street_gain_pp: [Option<f64>; 2],
    pub safety_groups: u64,
    pub safety_hands: u64,
    pub safety_upper: Option<f64>,
}

pub fn verdict(evidence: &DecisionEvidence) -> &'static str {
    if !evidence.trigger_pass {
        return "defer_trigger";
    }
    if !evidence.checks_pass || !evidence.equal_work {
        return "reject_checks";
    }
    if evidence.safety_groups != 256 || evidence.safety_hands != 3072 {
        return "defer_incomplete";
    }
    let (Some(interval), Some(safety_upper)) = (evidence.interval, evidence.safety_upper) else {
        return "defer_incomplete";
    };
    if !safety_upper.is_finite()
        || !interval.estimate_pp.is_finite()
        || !interval.lower_pp.is_finite()
        || !interval.upper_pp.is_finite()
        || interval.lower_pp > interval.upper_pp
        || evidence
            .nonpassive_gain_pp
            .iter()
            .chain(&evidence.street_gain_pp)
            .any(|gain| gain.is_none_or(|value| !value.is_finite()))
    {
        return "defer_incomplete";
    }
    if safety_upper < 0.0 {
        return "reject_safety";
    }
    if interval.lower_pp <= 2.0
        || evidence
            .nonpassive_gain_pp
            .iter()
            .any(|gain| gain.unwrap() <= 0.0)
        || evidence
            .street_gain_pp
            .iter()
            .any(|gain| gain.unwrap() < 0.0)
    {
        return "do_not_advance";
    }
    "recommend_confirmation"
}
