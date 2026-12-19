//! Capacity estimates from exact, resource-bounded menu traversal.
use std::path::Path;

use rinnegan_abstraction::MenuId;
use rinnegan_cards::deal;
use rinnegan_game::{HandContext, PublicState};
use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::{
    config::{ConfigError, sizing_config},
    counts::{Count, CountError, CountReport, TreeCounts, count_tree},
    limits::{BudgetLedger, HostLimits},
};

pub use crate::counts::SizeLimits;
pub const SIZING_VERSION: &str = "public-history-suffix-v1";
const GIB: f64 = 1_073_741_824.0;
const INDEX_SLOT_BYTES: u128 = 16;
const PREFIX_BYTES: u128 = 32;

#[derive(Debug, Error)]
pub enum SizeError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Count(#[from] CountError),
}

impl SizeError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Config(error) => error.exit_code(),
            Self::Count(_) => 5,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(error) => error.code(),
            Self::Count(CountError::Overflow) => "OVERFLOW",
            Self::Count(_) => "INVARIANT",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct StreetCapacity {
    street: &'static str,
    buckets: u32,
    dense_rows: Count,
    dense_action_slots: Count,
    payload_i32_bytes: Count,
    payload_f64_bytes: Count,
}

#[derive(Debug, Serialize)]
pub struct Capacity {
    scope: &'static str,
    streets: Vec<StreetCapacity>,
    dense_rows: Count,
    dense_action_slots: Count,
    payload_i32_bytes: Count,
    payload_i32_gib: f64,
    payload_f64_bytes: Count,
    payload_f64_gib: f64,
    assumptions: Value,
    categories: Value,
    sparse_occupancy: Option<Count>,
    sparse_resident_bytes: Option<Count>,
}

fn estimated_index_slots(rows: Count) -> Result<Count, CountError> {
    // At 80% load at least ceil(5 * rows / 4) slots are required.
    // Split quotient/remainder to avoid unnecessary intermediate overflow.
    let rows_over_four = rows.0.div_ceil(4);
    rows.checked_add(Count(rows_over_four))
}

fn comparison(bytes: Count, budget: u64, complete: bool) -> Value {
    let status = if bytes.0 > u128::from(budget) {
        "exceeds_budget"
    } else if complete {
        "within_estimated_budget"
    } else {
        "partial_below_budget"
    };
    json!({ "estimated_bytes": bytes, "reservation_bytes": budget, "status": status })
}

fn unknown(budget: u64, reason: &str) -> Value {
    json!({ "reservation_bytes": budget, "estimated_bytes": null, "status": "unknown", "reason": reason })
}

/// Full materialization estimates, or certified lower bounds when traversal stopped.
pub fn capacity(
    counts: &TreeCounts,
    buckets: [u32; 3],
    ledger: &BudgetLedger,
    complete: bool,
) -> Result<Capacity, CountError> {
    let mut streets = Vec::with_capacity(4);
    let mut dense_rows = Count::default();
    let mut dense_action_slots = Count::default();
    let mut prefixes = Count::default();
    for ((counts, buckets), street) in counts
        .streets
        .iter()
        .zip([169, buckets[0], buckets[1], buckets[2]])
        .zip(["preflop", "flop", "turn", "river"])
    {
        let factor = Count(u128::from(buckets));
        let rows = counts.betting.decisions.checked_mul(factor)?;
        let slots = counts.betting.action_slots.checked_mul(factor)?;
        dense_rows = dense_rows.checked_add(rows)?;
        dense_action_slots = dense_action_slots.checked_add(slots)?;
        prefixes = prefixes.checked_add(counts.histories)?;
        streets.push(StreetCapacity {
            street,
            buckets,
            dense_rows: rows,
            dense_action_slots: slots,
            payload_i32_bytes: slots.checked_mul(Count(4))?,
            payload_f64_bytes: slots.checked_mul(Count(8))?,
        });
    }
    let payload_i32_bytes = dense_action_slots.checked_mul(Count(4))?;
    let payload_f64_bytes = dense_action_slots.checked_mul(Count(8))?;
    let index_slots = estimated_index_slots(dense_rows)?;
    let index_bytes = index_slots.checked_mul(Count(INDEX_SLOT_BYTES))?;
    let prefix_bytes = prefixes.checked_mul(Count(PREFIX_BYTES))?;
    let preflop = &streets[0];
    // Optional averaging worksheet assumes one f64 sum per action and one
    // f64 denominator per row. Separate index/metadata is still unmeasured.
    let average_bytes = preflop
        .payload_f64_bytes
        .checked_add(preflop.dense_rows.checked_mul(Count(8))?)?;
    let reserve = &ledger.reservations;
    Ok(Capacity {
        scope: if complete {
            "full_materialization_estimate"
        } else {
            "partial_lower_bound"
        },
        streets,
        dense_rows,
        dense_action_slots,
        payload_i32_bytes,
        payload_i32_gib: payload_i32_bytes.0 as f64 / GIB,
        payload_f64_bytes,
        payload_f64_gib: payload_f64_bytes.0 as f64 / GIB,
        assumptions: json!({
            "regret_slot_bytes": [4, 8],
            "index_slot_bytes": INDEX_SLOT_BYTES,
            "assumed_index_load": 0.8,
            "configured_max_load": ledger.max_load,
            "index_slots_at_assumed_load": index_slots,
            "prefix_effective_bytes": PREFIX_BYTES,
            "prefix_count": prefixes,
            "prefix_convention": "one record per enumerated public state including phase transitions",
            "average_action_sum_bytes": 8,
            "average_row_denominator_bytes": 8,
            "index_alignment_and_skew": "unmeasured",
            "segment_padding": "unmeasured",
            "card_model_bytes": null,
            "card_cache_bytes": null,
            "card_feature_scratch_bytes": null,
            "worker_scratch_bytes": null,
            "other_runtime_bytes": null,
        }),
        categories: json!({
            "payload_i32": comparison(payload_i32_bytes, reserve.payload_bytes, complete),
            "payload_f64": comparison(payload_f64_bytes, reserve.payload_bytes, complete),
            "index_at_80_percent": comparison(index_bytes, reserve.index_bytes, complete),
            "history": comparison(prefix_bytes, reserve.history_bytes, complete),
            "optional_preflop_average": comparison(average_bytes, reserve.average_bytes, complete),
            "cards": unknown(reserve.cards_bytes, "card model, cache, feature scratch measured separately in card receipts"),
            "workers": unknown(reserve.workers_bytes, "training worker stacks, scratch and delta runs require pilot"),
            "merge": unknown(reserve.merge_bytes, "merge and persistence require pilot"),
            "other": unknown(reserve.other_bytes, "runtime, allocator and metadata require pilot"),
        }),
        sparse_occupancy: None,
        sparse_resident_bytes: None,
    })
}

#[derive(Debug, Serialize)]
pub struct MenuSizing {
    menu: String,
    menu_digest: String,
    traversal: CountReport,
    capacity: Capacity,
}

#[derive(Debug, Serialize)]
pub struct SizeReceipt {
    status: &'static str,
    version: &'static str,
    profile: String,
    rules_fingerprint: String,
    representative_deal_seed: u64,
    representative_deal_index: u64,
    ledger: BudgetLedger,
    menus: Vec<MenuSizing>,
    restricted: Vec<crate::restricted::RestrictedReport>,
}

/// Validate configuration without allocating the training reservations.
pub fn size_config(path: &Path, limits: SizeLimits) -> Result<SizeReceipt, SizeError> {
    let (profile, rules, buckets, ledger) = sizing_config(path)?;
    let host = HostLimits::detect()?;
    // The sizing stage allocates a fixed-capacity memo, not the training ledger.
    // Reserve room for traversal frames, histories, reports and engine scratch.
    let requested = u64::try_from(limits.max_memo_bytes)
        .ok()
        .and_then(|bytes| bytes.checked_add(16 * 1024 * 1024))
        .ok_or_else(|| ConfigError::invalid("sizing working memory overflows bytes"))?;
    if requested > host.process_bytes || requested > host.environment_bytes {
        return Err(ConfigError::HostLimit(format!(
            "sizing working memory {requested} exceeds effective process/environment ceiling"
        ))
        .into());
    }
    let context = HandContext::new("sizing-v1", deal(17, 0)).map_err(CountError::from)?;
    let mut menus = Vec::with_capacity(2);
    for menu in [MenuId::SmallV1, MenuId::WideV1] {
        let root = PublicState::with_context(&rules, &context).map_err(CountError::from)?;
        let traversal = count_tree(root, &context, menu, limits, true)?;
        let capacity = capacity(
            &traversal.counts,
            buckets,
            &ledger,
            traversal.status == "complete",
        )?;
        menus.push(MenuSizing {
            menu: menu.name().to_owned(),
            menu_digest: menu.digest().to_string(),
            traversal,
            capacity,
        });
    }
    let status = if menus
        .iter()
        .all(|report| report.traversal.status == "complete")
    {
        "complete"
    } else {
        "incomplete"
    };
    Ok(SizeReceipt {
        status,
        version: SIZING_VERSION,
        profile,
        rules_fingerprint: rules.fingerprint().to_string(),
        representative_deal_seed: 17,
        representative_deal_index: 0,
        ledger,
        menus,
        restricted: crate::restricted::restricted_reports()?,
    })
}
