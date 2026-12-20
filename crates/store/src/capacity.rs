//! Independent resident allocation ceilings and live/allocated usage receipts.
use serde::Serialize;

use crate::{ActionLayoutKind, Mixer, StoreError};

const MIB: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    pub payload: usize,
    pub index: usize,
    pub history: usize,
    pub average: usize,
    pub cards: usize,
    pub workers: usize,
    pub merge: usize,
    pub other: usize,
}

impl Ledger {
    pub const fn micro() -> Self {
        Self {
            payload: 8 * MIB,
            index: 8 * MIB,
            history: 8 * MIB,
            average: 8 * MIB,
            cards: 8 * MIB,
            workers: 8 * MIB,
            merge: 8 * MIB,
            other: 8 * MIB,
        }
    }

    /// Phase 17 micro parallel fixture reservation (320 MiB total).
    pub const fn micro_r1() -> Self {
        Self {
            payload: 8 * MIB,
            index: 8 * MIB,
            history: 8 * MIB,
            average: 8 * MIB,
            cards: 32 * MIB,
            workers: 192 * MIB,
            merge: 48 * MIB,
            other: 16 * MIB,
        }
    }

    pub fn total(self) -> Result<usize, StoreError> {
        [
            self.payload,
            self.index,
            self.history,
            self.average,
            self.cards,
            self.workers,
            self.merge,
            self.other,
        ]
        .into_iter()
        .try_fold(0usize, |total, value| {
            total
                .checked_add(value)
                .ok_or(StoreError::Numeric("ledger total"))
        })
    }

    pub fn check(self, usage: Self) -> Result<(), StoreError> {
        for (component, required, available) in [
            ("payload", usage.payload, self.payload),
            ("index", usage.index, self.index),
            ("history", usage.history, self.history),
            ("average", usage.average, self.average),
            ("cards", usage.cards, self.cards),
            ("workers", usage.workers, self.workers),
            ("merge", usage.merge, self.merge),
            ("other", usage.other, self.other),
        ] {
            check(component, required, available)?;
        }
        Ok(())
    }
}

pub(crate) fn check(
    component: &'static str,
    required: usize,
    available: usize,
) -> Result<(), StoreError> {
    if required > available {
        return Err(StoreError::Capacity {
            component,
            shard: None,
            required: required as u64,
            available: available as u64,
        });
    }
    Ok(())
}

pub(crate) fn add(a: usize, b: usize) -> Result<usize, StoreError> {
    a.checked_add(b)
        .ok_or(StoreError::Numeric("allocation byte sum"))
}

pub(crate) fn product(a: usize, b: usize) -> Result<usize, StoreError> {
    a.checked_mul(b)
        .ok_or(StoreError::Numeric("allocation byte product"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResidentLimits {
    pub payload_slots: usize,
    pub shard_count: usize,
    pub slots_per_shard: usize,
    pub prefix_nodes: usize,
    pub prefix_slots: usize,
    pub max_depth: usize,
    pub ledger: Ledger,
    pub mixer: Mixer,
    #[serde(default, skip_serializing_if = "ActionLayoutKind::is_wide")]
    pub action_layout: ActionLayoutKind,
}

impl Default for ResidentLimits {
    fn default() -> Self {
        Self {
            payload_slots: 2048,
            shard_count: 4,
            slots_per_shard: 256,
            prefix_nodes: 2048,
            prefix_slots: 4096,
            max_depth: 244,
            ledger: Ledger::micro(),
            mixer: Mixer::Stable,
            action_layout: ActionLayoutKind::Wide,
        }
    }
}

impl ResidentLimits {
    pub fn micro_r1() -> Self {
        Self {
            payload_slots: 32_768,
            shard_count: 4,
            slots_per_shard: 2048,
            prefix_nodes: 16_384,
            prefix_slots: 32_768,
            ledger: Ledger::micro_r1(),
            ..Self::default()
        }
    }

    pub(crate) fn validate(self) -> Result<(), StoreError> {
        if self.payload_slots == 0
            || !self.shard_count.is_power_of_two()
            || self.slots_per_shard == 0
            || self.prefix_nodes == 0
            || self.prefix_slots == 0
            || self.max_depth == 0
            || self.max_depth > 244
            || self.payload_slots as u64 > (1u64 << 48)
        {
            return Err(StoreError::Invalid("resident limits"));
        }
        self.ledger.total()?;
        Ok(())
    }
}
