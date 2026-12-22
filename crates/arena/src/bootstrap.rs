//! Paired whole-deck-group reduction and percentile uncertainty (Phase 23).
//! All hands use the frozen six-seat, 100-chip big-blind profile.

use crate::lineup::GroupRecord;
use serde::{Deserialize, Serialize};
use std::io::Write;
use thiserror::Error;

pub const BOOTSTRAP_SEED: u64 = 23_004;
pub const BOOTSTRAP_RESAMPLES: usize = 10_000;
pub const BOOTSTRAP_GENERATOR: &str = "splitmix64-v1";
pub const BOOTSTRAP_DOMAIN: &str = "rinnegan/phase-23/bootstrap/splitmix64-v1";
pub const BIG_BLIND_CHIPS: i64 = 100;
pub const ROTATIONS: usize = 6;
pub const SUPERIORITY_MARGIN: f64 = 0.005;
pub const NONINFERIORITY_MARGIN: f64 = -0.005;
pub const PILOT_GROUPS: usize = 256;
pub const PILOT_Z: f64 = 1.96;
pub const PILOT_HALF_WIDTH: f64 = 0.010;
pub const MIN_PRIMARY_GROUPS: usize = 1_024;
pub const MAX_PRIMARY_GROUPS: usize = 8_192;

#[derive(Debug, Error)]
pub enum StatisticsError {
    #[error("interval reporting requires 2..={MAX_PRIMARY_GROUPS} complete groups, got {0}")]
    GroupCount(usize),
    #[error("pilot requires exactly {PILOT_GROUPS} complete groups, got {0}")]
    PilotCount(usize),
    #[error("duplicate group ID {0}")]
    DuplicateGroup(u64),
    #[error("group {0} has a net chip utility outside the frozen stack profile")]
    Utility(u64),
    #[error("group {group_id} is invalid: {reason}")]
    InvalidGroup { group_id: u64, reason: String },
    #[error("could not write resample indices: {0}")]
    DrawsIo(#[from] std::io::Error),
    #[error("could not serialize resample indices: {0}")]
    DrawsJson(#[from] serde_json::Error),
}

/// Focal net chip utilities in BTN, SB, BB, UTG, HJ, CO order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupUtility {
    pub group_id: u64,
    pub candidate: [i64; ROTATIONS],
    pub incumbent: [i64; ROTATIONS],
}

impl GroupUtility {
    pub fn from_record(record: &GroupRecord) -> Result<Self, StatisticsError> {
        Self::from_record_with_focal_count(record, 1)
    }

    /// Sum each physical seat over its three appearances on the focal team.
    /// Keep these integer totals until team analysis divides by three.
    pub fn from_team_record(record: &GroupRecord) -> Result<Self, StatisticsError> {
        Self::from_record_with_focal_count(record, 3)
    }

    fn from_record_with_focal_count(
        record: &GroupRecord,
        focal_count: usize,
    ) -> Result<Self, StatisticsError> {
        record
            .validate()
            .map_err(|error| StatisticsError::InvalidGroup {
                group_id: record.group_id,
                reason: error.to_string(),
            })?;
        if usize::from(record.focal_count) != focal_count {
            return Err(StatisticsError::InvalidGroup {
                group_id: record.group_id,
                reason: "group focal count disagrees with analysis layout".to_owned(),
            });
        }
        let mut candidate = [0; ROTATIONS];
        let mut incumbent = [0; ROTATIONS];
        for pair in &record.pairs {
            let rotation = usize::from(pair.rotation);
            for player in 0..focal_count {
                let seat = (rotation + player * 2) % ROTATIONS;
                if pair.candidate.seats[seat] != pair.candidate.seats[rotation]
                    || pair.incumbent.seats[seat] != pair.incumbent.seats[rotation]
                {
                    return Err(StatisticsError::InvalidGroup {
                        group_id: record.group_id,
                        reason: "inconsistent focal team identities".to_owned(),
                    });
                }
                candidate[seat] += pair.candidate.utilities[seat];
                incumbent[seat] += pair.incumbent.utilities[seat];
            }
        }
        Ok(Self {
            group_id: record.group_id,
            candidate,
            incumbent,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Superiority {
    SupportedImprovement,
    EvidenceAgainstImprovement,
    SupportedLoss,
    Inconclusive,
}

/// The practical gain boundary is strict. Loss requires support below zero.
pub fn classify_superiority(lower: f64, upper: f64) -> Superiority {
    if lower > SUPERIORITY_MARGIN {
        Superiority::SupportedImprovement
    } else if upper < 0.0 {
        Superiority::SupportedLoss
    } else if upper < SUPERIORITY_MARGIN {
        Superiority::EvidenceAgainstImprovement
    } else {
        Superiority::Inconclusive
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PositionUtility {
    pub position: &'static str,
    pub candidate_net_chips: i64,
    pub incumbent_net_chips: i64,
    pub paired_net_chips: i64,
    pub paired_bb_per_hand_at_position: f64,
    pub contribution_bb_per_hand: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Analysis {
    pub study_id: String,
    pub groups: usize,
    pub hands: usize,
    pub focal_players_per_arm_hand: usize,
    pub big_blind_chips: i64,
    pub candidate_net_chips: i64,
    pub incumbent_net_chips: i64,
    pub paired_net_chips: i64,
    pub candidate_bb_per_hand: f64,
    pub incumbent_bb_per_hand: f64,
    pub mean_bb_per_hand: f64,
    pub mean_bb_per_100: f64,
    pub mean_mbb_per_hand: f64,
    pub group_sd_bb_per_hand: f64,
    pub standard_error_bb_per_hand: f64,
    pub lower_bb_per_hand: f64,
    pub upper_bb_per_hand: f64,
    pub positions: [PositionUtility; ROTATIONS],
    pub bootstrap_master_seed: u64,
    pub bootstrap_effective_seed: u64,
    pub bootstrap_generator: &'static str,
    pub bootstrap_domain: &'static str,
    pub bootstrap_resamples: usize,
    pub bootstrap_index_sampling: &'static str,
    pub bootstrap_percentiles: &'static str,
    pub bootstrap_scratch_bytes: usize,
    pub superiority_margin_bb_per_hand: f64,
    pub superiority: Superiority,
    pub noninferiority_margin_bb_per_hand: f64,
    pub noninferiority_statistical_gate: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PilotAdmission {
    pub pilot_groups: usize,
    pub pilot_hands: usize,
    pub pilot_group_sd_bb_per_hand: f64,
    pub target_half_width_bb_per_hand: f64,
    pub z: f64,
    pub required_groups: u64,
    pub admitted_groups: usize,
    pub projected_hands: usize,
    pub projected_half_width_bb_per_hand: f64,
    pub precision_shortfall: bool,
}

struct Reduction {
    candidate: [i64; ROTATIONS],
    incumbent: [i64; ROTATIONS],
    group_sums: Vec<i64>,
    focal_count: usize,
}

impl Reduction {
    fn new(groups: &[GroupUtility], focal_count: usize) -> Result<Self, StatisticsError> {
        if !(2..=MAX_PRIMARY_GROUPS).contains(&groups.len()) {
            return Err(StatisticsError::GroupCount(groups.len()));
        }
        let mut ordered: Vec<_> = groups.iter().collect();
        ordered.sort_unstable_by_key(|group| group.group_id);
        for pair in ordered.windows(2) {
            if pair[0].group_id == pair[1].group_id {
                return Err(StatisticsError::DuplicateGroup(pair[0].group_id));
            }
        }
        let mut candidate = [0; ROTATIONS];
        let mut incumbent = [0; ROTATIONS];
        let mut group_sums = Vec::with_capacity(groups.len());
        for group in ordered {
            // Each hand begins with 10,000 chips per seat. Net utility is
            // bounded by losing that stack or winning the five other stacks.
            if group
                .candidate
                .iter()
                .chain(&group.incumbent)
                .any(|&value| {
                    !(-10_000 * focal_count as i64..=50_000 * focal_count as i64).contains(&value)
                })
            {
                return Err(StatisticsError::Utility(group.group_id));
            }
            for seat in 0..ROTATIONS {
                candidate[seat] += group.candidate[seat];
                incumbent[seat] += group.incumbent[seat];
            }
            group_sums
                .push(group.candidate.iter().sum::<i64>() - group.incumbent.iter().sum::<i64>());
        }
        Ok(Self {
            candidate,
            incumbent,
            group_sums,
            focal_count,
        })
    }

    fn mean(&self) -> f64 {
        self.group_sums.iter().sum::<i64>() as f64
            / chip_divisor(self.group_sums.len(), self.focal_count)
    }

    fn standard_deviation(&self) -> f64 {
        let mean = self.mean();
        let sum_squared = self
            .group_sums
            .iter()
            .map(|&sum| (sum as f64 / chip_divisor(1, self.focal_count) - mean).powi(2))
            .sum::<f64>();
        (sum_squared / (self.group_sums.len() - 1) as f64).sqrt()
    }
}

fn chip_divisor(groups: usize, focal_count: usize) -> f64 {
    (groups * ROTATIONS * focal_count) as f64 * BIG_BLIND_CHIPS as f64
}

pub fn pilot_admission(groups: &[GroupUtility]) -> Result<PilotAdmission, StatisticsError> {
    if groups.len() != PILOT_GROUPS {
        return Err(StatisticsError::PilotCount(groups.len()));
    }
    let reduction = Reduction::new(groups, 1)?;
    let sd = reduction.standard_deviation();
    let required = (PILOT_Z * sd / PILOT_HALF_WIDTH).powi(2).ceil() as u64;
    let admitted = required.clamp(MIN_PRIMARY_GROUPS as u64, MAX_PRIMARY_GROUPS as u64) as usize;
    Ok(PilotAdmission {
        pilot_groups: groups.len(),
        pilot_hands: groups.len() * ROTATIONS * 2,
        pilot_group_sd_bb_per_hand: sd,
        target_half_width_bb_per_hand: PILOT_HALF_WIDTH,
        z: PILOT_Z,
        required_groups: required,
        admitted_groups: admitted,
        projected_hands: admitted * ROTATIONS * 2,
        projected_half_width_bb_per_hand: PILOT_Z * sd / (admitted as f64).sqrt(),
        precision_shortfall: required > MAX_PRIMARY_GROUPS as u64,
    })
}

pub(crate) struct SplitMix64(pub(crate) u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut result = self.0;
        result = (result ^ (result >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        result = (result ^ (result >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        result ^ (result >> 31)
    }

    pub(crate) fn index(&mut self, bound: usize) -> usize {
        let bound = bound as u64;
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let value = self.next();
            if value >= threshold {
                return (value % bound) as usize;
            }
        }
    }
}

fn effective_seed(study_id: &str, master_seed: u64) -> u64 {
    let mut hasher = blake3::Hasher::new_derive_key(BOOTSTRAP_DOMAIN);
    hasher.update(&master_seed.to_le_bytes());
    hasher.update(study_id.as_bytes());
    let hash = hasher.finalize();
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&hash.as_bytes()[..8]);
    u64::from_le_bytes(bytes)
}

/// Percentiles use linear interpolation at (B - 1) * p, with p represented
/// exactly as 1/40 or 39/40. Retain the weighted chip totals as integers.
fn percentile(sums: &[i64], numerator: usize, divisor: f64) -> f64 {
    let index = (sums.len() - 1) * numerator;
    let lower = index / 40;
    let remainder = (index % 40) as i64;
    let weighted = sums[lower] * (40 - remainder) + sums[lower + 1] * remainder;
    weighted as f64 / (40.0 * divisor)
}

/// Reduce complete groups in canonical ID order. A draw log is optional for
/// golden cross-checks: one JSON array of N zero-based canonical indices
/// per resample. Only one such array is allocated, regardless of study size.
pub fn analyze(
    study_id: &str,
    groups: &[GroupUtility],
    seed: u64,
    golden_draws: Option<&mut dyn Write>,
) -> Result<Analysis, StatisticsError> {
    analyze_with_focal_count(study_id, groups, seed, golden_draws, 1)
}

/// Balanced complementary three-versus-three lineups, reported per focal player.
pub fn analyze_team(
    study_id: &str,
    groups: &[GroupUtility],
    seed: u64,
    golden_draws: Option<&mut dyn Write>,
) -> Result<Analysis, StatisticsError> {
    analyze_with_focal_count(study_id, groups, seed, golden_draws, 3)
}

fn analyze_with_focal_count(
    study_id: &str,
    groups: &[GroupUtility],
    seed: u64,
    mut golden_draws: Option<&mut dyn Write>,
    focal_count: usize,
) -> Result<Analysis, StatisticsError> {
    let reduction = Reduction::new(groups, focal_count)?;
    let count = groups.len();
    let effective = effective_seed(study_id, seed);
    let mut rng = SplitMix64(effective);
    let mut sums = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    let mut draw = Vec::<usize>::new();
    if golden_draws.is_some() {
        draw.reserve_exact(count);
    }
    for _ in 0..BOOTSTRAP_RESAMPLES {
        draw.clear();
        let mut sum = 0;
        for _ in 0..count {
            let index = rng.index(count);
            sum += reduction.group_sums[index];
            if golden_draws.is_some() {
                draw.push(index);
            }
        }
        sums.push(sum);
        if let Some(writer) = golden_draws.as_deref_mut() {
            serde_json::to_writer(&mut *writer, &draw)?;
            writer.write_all(b"\n")?;
        }
    }
    sums.sort_unstable();
    let divisor = chip_divisor(count, focal_count);
    let lower = percentile(&sums, 1, divisor);
    let upper = percentile(&sums, 39, divisor);

    let candidate = reduction.candidate.iter().sum::<i64>();
    let incumbent = reduction.incumbent.iter().sum::<i64>();
    let mean = reduction.mean();
    let sd = reduction.standard_deviation();
    let positions = ["BTN", "SB", "BB", "UTG", "HJ", "CO"];
    Ok(Analysis {
        study_id: study_id.to_owned(),
        groups: count,
        hands: count * ROTATIONS * 2,
        focal_players_per_arm_hand: focal_count,
        big_blind_chips: BIG_BLIND_CHIPS,
        candidate_net_chips: candidate,
        incumbent_net_chips: incumbent,
        paired_net_chips: candidate - incumbent,
        candidate_bb_per_hand: candidate as f64 / divisor,
        incumbent_bb_per_hand: incumbent as f64 / divisor,
        mean_bb_per_hand: mean,
        mean_bb_per_100: 100.0 * mean,
        mean_mbb_per_hand: 1000.0 * mean,
        group_sd_bb_per_hand: sd,
        standard_error_bb_per_hand: sd / (count as f64).sqrt(),
        lower_bb_per_hand: lower,
        upper_bb_per_hand: upper,
        positions: std::array::from_fn(|seat| {
            let candidate = reduction.candidate[seat];
            let incumbent = reduction.incumbent[seat];
            PositionUtility {
                position: positions[seat],
                candidate_net_chips: candidate,
                incumbent_net_chips: incumbent,
                paired_net_chips: candidate - incumbent,
                paired_bb_per_hand_at_position: (candidate - incumbent) as f64
                    / ((count * focal_count) as f64 * BIG_BLIND_CHIPS as f64),
                contribution_bb_per_hand: (candidate - incumbent) as f64 / divisor,
            }
        }),
        bootstrap_master_seed: seed,
        bootstrap_effective_seed: effective,
        bootstrap_generator: BOOTSTRAP_GENERATOR,
        bootstrap_domain: BOOTSTRAP_DOMAIN,
        bootstrap_resamples: BOOTSTRAP_RESAMPLES,
        bootstrap_index_sampling: "reject u64 values below 2^64 mod N; return value mod N",
        bootstrap_percentiles: "2.5% and 97.5%, linear interpolation at (B-1)p",
        bootstrap_scratch_bytes: reduction.group_sums.capacity() * size_of::<i64>()
            + sums.capacity() * size_of::<i64>()
            + draw.capacity() * size_of::<usize>(),
        superiority_margin_bb_per_hand: SUPERIORITY_MARGIN,
        superiority: classify_superiority(lower, upper),
        noninferiority_margin_bb_per_hand: NONINFERIORITY_MARGIN,
        noninferiority_statistical_gate: lower > NONINFERIORITY_MARGIN,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    fn uniform(group_id: u64, chip_difference: i64) -> GroupUtility {
        GroupUtility {
            group_id,
            candidate: [chip_difference; ROTATIONS],
            incumbent: [0; ROTATIONS],
        }
    }

    #[test]
    fn symmetry_and_order() {
        let groups = [
            uniform(0, -70),
            uniform(1, 21),
            uniform(2, 231),
            uniform(3, -9),
        ];
        let report = analyze("symmetry", &groups, BOOTSTRAP_SEED, None).unwrap();
        let mut swapped = groups.clone();
        swapped.reverse();
        assert_eq!(
            report,
            analyze("symmetry", &swapped, BOOTSTRAP_SEED, None).unwrap()
        );
        for group in &mut swapped {
            std::mem::swap(&mut group.candidate, &mut group.incumbent);
        }
        let mirrored = analyze("symmetry", &swapped, BOOTSTRAP_SEED, None).unwrap();
        assert_eq!(report.mean_bb_per_hand, -mirrored.mean_bb_per_hand);
        assert_eq!(report.lower_bb_per_hand, -mirrored.upper_bb_per_hand);
        assert_eq!(report.upper_bb_per_hand, -mirrored.lower_bb_per_hand);
        assert_eq!(report.group_sd_bb_per_hand, mirrored.group_sd_bb_per_hand);
        assert_ne!(
            report.bootstrap_effective_seed,
            effective_seed("independent", BOOTSTRAP_SEED)
        );
    }

    #[test]
    fn decision_boundaries_are_strict() {
        assert_eq!(classify_superiority(0.005, 0.02), Superiority::Inconclusive);
        assert_eq!(
            classify_superiority(0.002, 0.005),
            Superiority::Inconclusive
        );
        assert_eq!(
            classify_superiority(0.006, 0.02),
            Superiority::SupportedImprovement
        );
        assert_eq!(
            classify_superiority(-0.02, 0.004),
            Superiority::EvidenceAgainstImprovement
        );
        assert_eq!(
            classify_superiority(-0.02, -0.001),
            Superiority::SupportedLoss
        );
        let boundary = [uniform(0, -1), uniform(1, 0)];
        let report = analyze("compression", &boundary, BOOTSTRAP_SEED, None).unwrap();
        assert!(!report.noninferiority_statistical_gate);
    }

    #[test]
    fn rejects_layout_mismatch_even_for_identical_seat_maps() {
        use crate::lineup::{HandRecord, RotationPair};

        let hand = HandRecord {
            utilities: [10, -10, 0, 0, 0, 0],
            seats: std::array::from_fn(|_| "diagnostic-v1:Passive".to_owned()),
            transcript_digest: "0".repeat(64),
            coverage: Vec::new(),
            trace: None,
        };
        let mut record = GroupRecord {
            study_hash: "1".repeat(64),
            group_id: 0,
            deck_digest: "2".repeat(64),
            focal_count: 1,
            pairs: std::array::from_fn(|seat| RotationPair {
                rotation: seat as u8,
                candidate: hand.clone(),
                incumbent: hand.clone(),
            }),
        };
        assert_eq!(
            GroupUtility::from_record(&record).unwrap().candidate,
            hand.utilities
        );
        assert!(GroupUtility::from_team_record(&record).is_err());
        record.focal_count = 3;
        assert!(GroupUtility::from_record(&record).is_err());
        assert_eq!(
            GroupUtility::from_team_record(&record).unwrap().candidate,
            [30, -30, 0, 0, 0, 0]
        );
    }

    #[test]
    fn rejects_invalid_groups() {
        assert!(matches!(
            analyze("short", &[uniform(0, 0)], BOOTSTRAP_SEED, None),
            Err(StatisticsError::GroupCount(1))
        ));
        assert!(matches!(
            analyze(
                "duplicate",
                &[uniform(0, 0), uniform(0, 0)],
                BOOTSTRAP_SEED,
                None
            ),
            Err(StatisticsError::DuplicateGroup(0))
        ));
        assert!(matches!(
            analyze(
                "utility",
                &[uniform(0, -10_001), uniform(1, 0)],
                BOOTSTRAP_SEED,
                None
            ),
            Err(StatisticsError::Utility(0))
        ));
    }

    #[test]
    fn pilot_admission_bounds() {
        let groups: Vec<_> = (0..PILOT_GROUPS as u64).map(|id| uniform(id, 0)).collect();
        let pilot = pilot_admission(&groups).unwrap();
        assert_eq!(pilot.required_groups, 0);
        assert_eq!(pilot.admitted_groups, MIN_PRIMARY_GROUPS);
        assert!(!pilot.precision_shortfall);
        let variable: Vec<_> = (0..PILOT_GROUPS as u64)
            .map(|id| uniform(id, if id % 2 == 0 { -100 } else { 100 }))
            .collect();
        let pilot = pilot_admission(&variable).unwrap();
        assert_eq!(pilot.admitted_groups, MAX_PRIMARY_GROUPS);
        assert!(pilot.precision_shortfall);
        assert_eq!(pilot.projected_hands, 98_304);
    }

    #[test]
    fn golden_cross_check() {
        let zero = vec![uniform(0, 2), uniform(1, 2)];
        let negative = vec![uniform(0, -19), uniform(1, -6), uniform(2, -13)];
        let outliers = vec![
            GroupUtility {
                group_id: 0,
                candidate: [-103, 44, 37, 11, -7, -1000],
                incumbent: [6, -250, 19, -40, 4, 22],
            },
            uniform(1, -9),
            uniform(2, -7),
            uniform(3, 900),
        ];
        let swapped = outliers
            .iter()
            .map(|group| GroupUtility {
                group_id: group.group_id,
                candidate: group.incumbent,
                incumbent: group.candidate,
            })
            .collect();
        let touching = vec![uniform(0, 0), uniform(1, 1)];
        let team = vec![uniform(0, 5), uniform(1, 7)];
        let output = std::env::var_os("RINNEGAN_M16_GOLDEN_DIR").map(PathBuf::from);
        if let Some(dir) = &output {
            fs::create_dir_all(dir).unwrap();
        }
        for (name, study, groups) in [
            ("zero_variance", "constant", zero),
            ("negative_utility", "negative", negative),
            ("asymmetric_outliers", "outliers", outliers),
            ("swapped_arms", "outliers", swapped),
            ("inconclusive", "touching", touching),
            ("team_per_player", "team", team),
        ] {
            let mut draws = Vec::new();
            let report = if name == "team_per_player" {
                let report =
                    analyze_team(study, &groups, BOOTSTRAP_SEED, Some(&mut draws)).unwrap();
                assert_eq!(report.mean_bb_per_hand, 0.02);
                report
            } else {
                analyze(study, &groups, BOOTSTRAP_SEED, Some(&mut draws)).unwrap()
            };
            assert!(report.lower_bb_per_hand <= report.upper_bb_per_hand);
            if let Some(dir) = &output {
                fs::write(dir.join(format!("{name}-draws.jsonl")), draws).unwrap();
                let evidence = serde_json::json!({"groups": groups, "analysis": report});
                fs::write(
                    dir.join(format!("{name}.json")),
                    serde_json::to_vec_pretty(&evidence).unwrap(),
                )
                .unwrap();
            }
        }
    }
}
