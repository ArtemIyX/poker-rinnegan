//! Frozen numerical contract for committed cumulative regrets.
use serde::{Deserialize, Serialize};

use crate::{ActionToken, LogicalKey, StoreError};

pub const INTEGER_ROUNDING: &str = "ties-even";
pub const INTEGER_QUANTIZER: &str = "epoch-sum-v1";
pub const INTEGER_REDUCTION: &str = "adjacent-pair-v1";
pub const F32_UPDATE_CONTRACT: &str = "f32-epoch-add-v1";

/// Only the cumulative payload varies. Deltas remain binary64.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum RegretFormat {
    #[default]
    F64,
    DiscountedF64,
    F32,
    I32 {
        units_per_chip: u32,
    },
}

impl RegretFormat {
    pub fn validate(self) -> Result<(), StoreError> {
        match self {
            Self::F32 => validate_f32_execution(),
            Self::F64
            | Self::DiscountedF64
            | Self::I32 {
                units_per_chip: 1 | 4 | 16 | 64 | 256,
            } => Ok(()),
            _ => Err(StoreError::Invalid("unsupported integer regret scale")),
        }
    }

    pub const fn stride(self) -> usize {
        match self {
            Self::F64 | Self::DiscountedF64 => size_of::<f64>(),
            Self::F32 => size_of::<f32>(),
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

/// Verify the active execution environment retains subnormals and performs
/// nearest-even narrowing. Prevent constant folding of the runtime probe.
pub fn validate_f32_execution() -> Result<(), StoreError> {
    let smallest = std::hint::black_box(f32::from_bits(1));
    let smallest_wide = f64::from(smallest);
    let half = std::hint::black_box(f64::from_bits((1023 - 150) << 52));
    let midpoint = std::hint::black_box(16_777_217.0f64);
    let odd_midpoint = std::hint::black_box(16_777_219.0f64);
    let tiny_f64 = std::hint::black_box(f64::from_bits(1));
    let f64_half_ulp = std::hint::black_box(f64::from_bits((1023 - 53) << 52));
    let one = std::hint::black_box(1.0f64);
    let one_odd = std::hint::black_box(f64::from_bits(1.0f64.to_bits() + 1));
    if (tiny_f64 + tiny_f64).to_bits() != 2
        || (one + f64_half_ulp).to_bits() != 1.0f64.to_bits()
        || (one_odd + f64_half_ulp).to_bits() != 1.0f64.to_bits() + 2
        || smallest_wide.to_bits() != ((1023 - 149) << 52)
        || (smallest_wide as f32).to_bits() != 1
        || ((smallest_wide + smallest_wide) as f32).to_bits() != 2
        || (half as f32).to_bits() != 0
        || ((-half) as f32).to_bits() != 0x8000_0000
        || (midpoint as f32).to_bits() != 16_777_216.0f32.to_bits()
        || (odd_midpoint as f32).to_bits() != 16_777_220.0f32.to_bits()
    {
        return Err(StoreError::Numeric(
            "incompatible binary32 rounding or gradual underflow",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error(
    "f32 regret refused at generation {attempted_generation}, key {key:?}, action {action:?}, prior bits {prior_bits:#010x}, delta bits {delta_bits:#018x}, candidate bits {candidate_bits:#018x}"
)]
pub struct F32RegretError {
    pub key: LogicalKey,
    pub action: ActionToken,
    pub prior_bits: u32,
    pub delta_bits: u64,
    pub candidate_bits: u64,
    pub attempted_generation: u64,
}

/// Disjoint categories of absorbed or underflowed updates. Magnitudes are
/// expressed in chips. Subnormal results are independently counted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct F32UpdateDiagnostics {
    pub addition_lost_mass: f64,
    pub absorbed_mass: f64,
    pub underflow_mass: f64,
    pub subnormal: bool,
}

fn checked_f32_narrow(
    old: f32,
    delta: f64,
    candidate: f64,
    key: &LogicalKey,
    action: ActionToken,
    attempted_generation: u64,
) -> Result<f32, StoreError> {
    let refused = || {
        StoreError::F32(Box::new(F32RegretError {
            key: key.clone(),
            action,
            prior_bits: old.to_bits(),
            delta_bits: delta.to_bits(),
            candidate_bits: candidate.to_bits(),
            attempted_generation,
        }))
    };
    if !old.is_finite()
        || !delta.is_finite()
        || !candidate.is_finite()
        || candidate.abs() > f64::from(f32::MAX)
    {
        return Err(refused());
    }
    let next = candidate as f32;
    if !next.is_finite() {
        return Err(refused());
    }
    Ok(next)
}

/// Widen old exactly, add the reduced binary64 delta, then narrow once.
/// The sign of zero is the IEEE result of the f64 addition and conversion.
pub fn checked_f32_update(
    old: f32,
    delta: f64,
    key: &LogicalKey,
    action: ActionToken,
    attempted_generation: u64,
) -> Result<(f32, F32UpdateDiagnostics), StoreError> {
    let old_wide = f64::from(old);
    let candidate = old_wide + delta;
    let next = checked_f32_narrow(old, delta, candidate, key, action, attempted_generation)?;
    let mut diagnostics = F32UpdateDiagnostics {
        subnormal: next.is_subnormal(),
        ..F32UpdateDiagnostics::default()
    };
    if delta != 0.0 && candidate == old_wide {
        diagnostics.addition_lost_mass = delta.abs();
    } else if candidate != 0.0 && next == 0.0 {
        diagnostics.underflow_mass = candidate.abs();
    } else if candidate != old_wide && next == old {
        diagnostics.absorbed_mass = (candidate - old_wide).abs();
    }
    Ok((next, diagnostics))
}

/// Narrow an absolute diagnostic conversion without adding an artificial
/// positive zero, preserving the sign of a negative zero source.
pub fn checked_f32_conversion(
    value: f64,
    key: &LogicalKey,
    action: ActionToken,
    attempted_generation: u64,
) -> Result<f32, StoreError> {
    checked_f32_narrow(0.0, value, value, key, action, attempted_generation)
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
