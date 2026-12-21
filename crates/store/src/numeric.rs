//! Frozen numerical contract for committed cumulative regrets.
use serde::{Deserialize, Serialize};

use crate::{ActionToken, LogicalKey, StoreError};

pub const INTEGER_ROUNDING: &str = "ties-even";
pub const INTEGER_QUANTIZER: &str = "epoch-sum-v1";
pub const INTEGER_REDUCTION: &str = "adjacent-pair-v1";

/// Only the cumulative payload is fixed point. Deltas remain binary64.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum RegretFormat {
    #[default]
    F64,
    I32 {
        units_per_chip: u32,
    },
}

impl RegretFormat {
    pub fn validate(self) -> Result<(), StoreError> {
        match self {
            Self::F64
            | Self::I32 {
                units_per_chip: 1 | 4 | 16 | 64 | 256,
            } => Ok(()),
            _ => Err(StoreError::Invalid("unsupported integer regret scale")),
        }
    }

    pub const fn stride(self) -> usize {
        match self {
            Self::F64 => size_of::<f64>(),
            Self::I32 { .. } => size_of::<i32>(),
        }
    }
}

/// A reproducible numeric refusal. Floating-point fields use exact IEEE-754
/// bits, including nonfinite inputs, so diagnostics can round-trip through JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error(
    "integer regret refused at generation {attempted_generation}, key {key:?}, action {action:?}, scale {units_per_chip}, prior {prior_units}, aggregate bits {aggregate_bits:#018x}, rounded increment bits {rounded_increment_bits:#018x}"
)]
pub struct IntegerRegretError {
    pub key: LogicalKey,
    pub action: ActionToken,
    pub units_per_chip: u32,
    pub prior_units: i32,
    pub aggregate_bits: u64,
    pub rounded_increment_bits: u64,
    pub attempted_generation: u64,
}

/// Quantize a single already-reduced epoch aggregate, then add it exactly in
/// widened units. The increment itself need not fit i32: an opposite-sign
/// prior can make a wider increment valid. No float-to-integer cast occurs
/// before checking the exact integer-valued binary64 increment against bounds.
pub fn checked_integer_update(
    old: i32,
    delta: f64,
    units_per_chip: u32,
    key: &LogicalKey,
    action: ActionToken,
    attempted_generation: u64,
) -> Result<(i32, i64), StoreError> {
    RegretFormat::I32 { units_per_chip }.validate()?;

    let scaled = delta * f64::from(units_per_chip);
    let rounded = scaled.round_ties_even();
    let old_wide = i64::from(old);
    let minimum = i64::from(i32::MIN) - old_wide;
    let maximum = i64::from(i32::MAX) - old_wide;
    let refused = || {
        StoreError::Integer(Box::new(IntegerRegretError {
            key: key.clone(),
            action,
            units_per_chip,
            prior_units: old,
            aggregate_bits: delta.to_bits(),
            rounded_increment_bits: rounded.to_bits(),
            attempted_generation,
        }))
    };
    // These signed bounds are at most 2^32-1 in magnitude, and therefore
    // individually exactly representable in binary64.
    if !delta.is_finite()
        || !scaled.is_finite()
        || !rounded.is_finite()
        || rounded < minimum as f64
        || rounded > maximum as f64
    {
        return Err(refused());
    }
    let increment = rounded as i64;
    let result = old_wide.checked_add(increment).ok_or_else(refused)?;
    let result = i32::try_from(result).map_err(|_| refused())?;
    Ok((result, increment))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(old: i32, delta: f64, scale: u32) -> Result<(i32, i64), StoreError> {
        checked_integer_update(
            old,
            delta,
            scale,
            &LogicalKey {
                path: Vec::new(),
                actor: 0,
                street: 0,
                bucket: 0,
            },
            ActionToken { tag: 0, total: 0 },
            23,
        )
    }

    #[test]
    fn signed_ties_and_widened_cancellation() {
        for (delta, expected) in [
            (0.5, 0),
            (1.5, 2),
            (2.5, 2),
            (-0.5, 0),
            (-1.5, -2),
            (-2.5, -2),
        ] {
            assert_eq!(
                update(3, delta, 1).unwrap(),
                (3 + expected, i64::from(expected))
            );
            assert_eq!(
                update(3, delta / 16.0, 16).unwrap(),
                (3 + expected, i64::from(expected))
            );
        }
        let span = i64::from(i32::MAX) - i64::from(i32::MIN);
        assert_eq!(update(i32::MIN, span as f64, 1).unwrap(), (i32::MAX, span));
        assert_eq!(
            update(i32::MAX, -(span as f64), 1).unwrap(),
            (i32::MIN, -span)
        );
    }

    #[test]
    fn rejects_invalid_before_cast() {
        for (old, delta) in [
            (i32::MAX, 1.0),
            (i32::MIN, -1.0),
            (0, f64::NAN),
            (0, f64::INFINITY),
            (0, f64::MAX),
        ] {
            let StoreError::Integer(refused) = update(old, delta, 16).unwrap_err() else {
                panic!("expected structured refusal");
            };
            assert_eq!(refused.prior_units, old);
            assert_eq!(refused.aggregate_bits, delta.to_bits());
            assert_eq!(refused.attempted_generation, 23);
        }
        assert!(update(0, 0.0, 0).is_err());
    }
}
