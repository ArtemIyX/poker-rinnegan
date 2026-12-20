//! Conservative capacity projection over committed-pass measurements.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::ConfigError;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    /// Occupied units or independently observed peak charge.
    pub used: u64,
    pub limit: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub next_pass: u64,
    pub resources: BTreeMap<String, Resource>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ResourceProjection {
    pub used: u64,
    pub limit: u64,
    pub slope_numerator: u64,
    pub slope_denominator: u64,
    pub observed_slope_numerator: u64,
    pub observed_slope_denominator: u64,
    pub fixed_growth_reserve: u64,
    /// Descriptive mean; admission uses exact rational arithmetic.
    pub average_growth_per_pass: f64,
    pub projected: u128,
    pub safe_passes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Forecast {
    pub requested_passes: u64,
    pub epoch_passes: u64,
    pub safe_passes: u64,
    pub admitted: bool,
    pub limiting_resource: Option<String>,
    pub first_sample_pass: u64,
    pub last_sample_pass: u64,
    pub measured_intervals: usize,
    pub diagnostic_recommended: bool,
    pub resources: BTreeMap<String, ResourceProjection>,
}

fn invalid(message: impl Into<String>) -> ConfigError {
    ConfigError::invalid(message)
}

fn checked_product(a: u128, b: u128) -> Result<u128, ConfigError> {
    a.checked_mul(b)
        .ok_or_else(|| invalid("resource projection arithmetic overflow"))
}

/// Use the highest positive slope in the four most recent complete intervals.
/// Category units are independent; callers supply each physical/logical limit,
/// including individual shard occupancy and observed transient peaks. Missing
/// resources, changed geometry and incomplete intervals invalidate the series.
pub fn forecast(
    samples: &[Sample],
    requested_passes: u64,
    epoch_passes: u64,
) -> Result<Forecast, ConfigError> {
    forecast_with_floors(samples, requested_passes, epoch_passes, &BTreeMap::new())
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GrowthFloor {
    pub numerator: u64,
    pub denominator: u64,
    pub fixed_reserve: u64,
}

pub(crate) fn forecast_with_floors(
    samples: &[Sample],
    requested_passes: u64,
    epoch_passes: u64,
    floors: &BTreeMap<String, GrowthFloor>,
) -> Result<Forecast, ConfigError> {
    if samples.len() < 2 {
        return Err(invalid("capacity forecast needs at least two measurements"));
    }
    if epoch_passes == 0 || requested_passes == 0 || !requested_passes.is_multiple_of(epoch_passes)
    {
        return Err(invalid(
            "resource forecast requires a positive whole-epoch span",
        ));
    }
    let recent = &samples[samples.len().saturating_sub(5)..];
    let first = &recent[0];
    let last = &recent[recent.len() - 1];
    if first.resources.is_empty() || !first.next_pass.is_multiple_of(epoch_passes) {
        return Err(invalid(
            "capacity forecast lacks complete resource measurements",
        ));
    }
    for interval in recent.windows(2) {
        let [before, after] = interval else {
            unreachable!()
        };
        if before.next_pass >= after.next_pass
            || !after.next_pass.is_multiple_of(epoch_passes)
            || before.resources.len() != after.resources.len()
            || before.resources.iter().any(|(name, old)| {
                after
                    .resources
                    .get(name)
                    .is_none_or(|new| old.limit != new.limit)
            })
        {
            return Err(invalid(
                "capacity forecast has missing measurements, changed limits or invalid boundaries",
            ));
        }
    }

    let mut resources = BTreeMap::new();
    let mut safe_passes = u64::MAX / epoch_passes * epoch_passes;
    let mut limiting_resource = None;
    for (name, resource) in &last.resources {
        let mut numerator = 0u64;
        let mut denominator = 1u64;
        let mut total_growth = 0u128;
        for interval in recent.windows(2) {
            let before = &interval[0];
            let after = &interval[1];
            let growth = after.resources[name]
                .used
                .saturating_sub(before.resources[name].used);
            let passes = after.next_pass - before.next_pass;
            total_growth += u128::from(growth);
            if u128::from(growth) * u128::from(denominator)
                > u128::from(numerator) * u128::from(passes)
            {
                numerator = growth;
                denominator = passes;
            }
        }
        let observed_slope_numerator = numerator;
        let observed_slope_denominator = denominator;
        let fixed_growth_reserve = if let Some(floor) = floors.get(name) {
            if floor.denominator == 0 {
                return Err(invalid("invalid growth floor denominator"));
            }
            if u128::from(floor.numerator) * u128::from(denominator)
                > u128::from(numerator) * u128::from(floor.denominator)
            {
                numerator = floor.numerator;
                denominator = floor.denominator;
            }
            floor.fixed_reserve
        } else {
            0
        };
        let scaled_numerator = 6 * u128::from(numerator);
        let scaled_denominator = 5 * u128::from(denominator);
        let projected_growth = checked_product(scaled_numerator, u128::from(requested_passes))?
            .div_ceil(scaled_denominator);
        let base = u128::from(resource.used) + u128::from(fixed_growth_reserve);
        let projected = base
            .checked_add(projected_growth)
            .ok_or_else(|| invalid("resource projection arithmetic overflow"))?;
        let permitted = if base > u128::from(resource.limit) {
            0
        } else {
            let available = u128::from(resource.limit) - base;
            let span = checked_product(available, scaled_denominator)?
                .checked_div(scaled_numerator)
                .unwrap_or(u128::from(u64::MAX));
            span.min(u128::from(u64::MAX)) as u64
        };
        let permitted = permitted / epoch_passes * epoch_passes;
        if permitted < safe_passes
            || (limiting_resource.is_none() && projected > u128::from(resource.limit))
        {
            safe_passes = permitted;
            limiting_resource = Some(name.clone());
        }
        resources.insert(
            name.clone(),
            ResourceProjection {
                used: resource.used,
                limit: resource.limit,
                slope_numerator: numerator,
                slope_denominator: denominator,
                observed_slope_numerator,
                observed_slope_denominator,
                fixed_growth_reserve,
                average_growth_per_pass: total_growth as f64
                    / (last.next_pass - first.next_pass) as f64,
                projected,
                safe_passes: permitted,
            },
        );
    }
    Ok(Forecast {
        requested_passes,
        epoch_passes,
        safe_passes,
        admitted: requested_passes <= safe_passes
            && resources
                .values()
                .all(|resource| resource.projected <= u128::from(resource.limit)),
        limiting_resource,
        first_sample_pass: first.next_pass,
        last_sample_pass: last.next_pass,
        measured_intervals: recent.len() - 1,
        diagnostic_recommended: false,
        resources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measurement(next_pass: u64, used: u64, limit: u64) -> Sample {
        Sample {
            next_pass,
            resources: BTreeMap::from([("history".into(), Resource { used, limit })]),
        }
    }

    #[test]
    fn last_four_intervals_and_independent_limit_checks() {
        let observed = [
            measurement(0, 0, 10_000),
            measurement(96, 1000, 10_000),
            measurement(192, 1010, 10_000),
            measurement(288, 1020, 10_000),
            measurement(384, 1030, 10_000),
            measurement(480, 1050, 10_000),
        ];
        let result = forecast(&observed, 96, 96).unwrap();
        assert_eq!(result.measured_intervals, 4);
        assert_eq!(result.first_sample_pass, 96);
        assert_eq!(result.resources["history"].projected, 1074);
        assert_eq!(result.resources["history"].slope_numerator, 20);
        assert!(result.admitted);
        let full = [measurement(0, 10, 10), measurement(96, 11, 10)];
        assert!(!forecast(&full, 96, 96).unwrap().admitted);
        let changed = [measurement(0, 10, 10), measurement(96, 11, 20)];
        assert!(forecast(&changed, 96, 96).is_err());
        let overflow = [
            measurement(0, 0, u64::MAX),
            measurement(1, u64::MAX, u64::MAX),
        ];
        assert!(forecast(&overflow, u64::MAX, 1).is_err());
    }
}
