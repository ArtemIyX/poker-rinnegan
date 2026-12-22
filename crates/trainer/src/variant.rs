//! Versioned learning contracts, independent of the worker and export contracts.
use rinnegan_store::RegretFormat;
use serde::{Deserialize, Serialize};

use crate::{TrainError, epoch, pruning::PruningConfig};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearningVariant {
    #[default]
    R1,
    R2,
    R3(PruningConfig),
}

pub const R2_CONTRACT: &str = "resident-r2-v1/external-sampling/current-v1/f64-le/lazy-linear-k-over-t-v1/no-pruning/6-pass-chunk/96-pass-epoch/adjacent-pair-v1/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0";
pub const R3_CONTRACT: &str = "resident-r3-v1/external-sampling/current-v1/f64-le/target-zero-mass-pruning-v1/6-pass-chunk/96-pass-epoch/filtered-adjacent-pair-v1/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0/prune-high53-lt-0.05-v1";

impl LearningVariant {
    pub fn validate(self, epoch_passes: u64, format: RegretFormat) -> Result<(), TrainError> {
        match (self, format, epoch_passes) {
            (Self::R1, RegretFormat::DiscountedF64, _) => {
                Err(TrainError::Invalid("R2 requires its learning variant"))
            }
            (Self::R1, _, passes) => {
                epoch::contract_for_format(passes, format)?;
                Ok(())
            }
            (Self::R2, RegretFormat::DiscountedF64, 96) => Ok(()),
            (Self::R3(config), RegretFormat::F64, 96) => config.validate(),
            _ => Err(TrainError::Invalid(
                "unsupported learning variant or regret format",
            )),
        }
    }

    pub const fn pruning(self) -> Option<PruningConfig> {
        match self {
            Self::R3(config) => Some(config),
            _ => None,
        }
    }

    pub const fn is_r1(&self) -> bool {
        matches!(self, Self::R1)
    }
}

pub fn contract_for_variant(
    epoch_passes: u64,
    format: RegretFormat,
    variant: LearningVariant,
) -> Result<String, TrainError> {
    variant.validate(epoch_passes, format)?;
    Ok(match variant {
        LearningVariant::R1 => epoch::contract_for_format(epoch_passes, format)?.to_owned(),
        LearningVariant::R2 => R2_CONTRACT.to_owned(),
        LearningVariant::R3(config) => format!(
            "{R3_CONTRACT}/threshold={:016x}/warmup={}/forced_interval={}",
            config.threshold_bits, config.warmup_epochs, config.forced_interval_epochs
        ),
    })
}
