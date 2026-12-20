//! Fixed-capacity exact-key linear probing. No automatic rehash or growth.
use crate::{PackedKey, StoreError};
use std::mem::{align_of, size_of};

/// Stable SplitMix64 finalizer, or constant mixer for deliberate collision tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum Mixer {
    Stable,
    Constant,
}
impl Mixer {
    pub fn mix(self, mut word: u64) -> u64 {
        match self {
            Self::Stable => {
                word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                word ^ (word >> 31)
            }
            Self::Constant => 0,
        }
    }
    pub const fn tag(self) -> u8 {
        match self {
            Self::Stable => 0,
            Self::Constant => 1,
        }
    }
}

/// Zero key is the only empty sentinel; a valid packed key cannot be zero.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct IndexSlot {
    pub key: u64,
    pub descriptor: u64,
}
const _: () = assert!(size_of::<IndexSlot>() == 16);
const _: () = assert!(align_of::<IndexSlot>() == 8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Placement {
    pub shard: usize,
    pub slot: usize,
    pub entry: IndexSlot,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum ProbeOutcome {
    Hit { slot: usize, descriptor: u64 },
    Vacant { slot: usize },
    Exhausted,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Probe {
    pub shard: usize,
    pub outcome: ProbeOutcome,
    pub probes: usize,
    pub collisions: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum LoadWarning {
    Normal,
    Warn,
}

#[derive(Debug)]
pub struct ShardIndex {
    slots: Vec<IndexSlot>,
    occupancy: Vec<usize>,
    slots_per_shard: usize,
    mixer: Mixer,
}

impl ShardIndex {
    pub fn new(
        shard_count: usize,
        slots_per_shard: usize,
        mixer: Mixer,
    ) -> Result<Self, StoreError> {
        if shard_count == 0 || !shard_count.is_power_of_two() || slots_per_shard == 0 {
            return Err(StoreError::Invalid("invalid shard geometry"));
        }
        let count = shard_count
            .checked_mul(slots_per_shard)
            .ok_or(StoreError::Numeric("index capacity"))?;
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(count)
            .map_err(|_| StoreError::Allocation)?;
        slots.resize(count, IndexSlot::default());
        let mut occupancy = Vec::new();
        occupancy
            .try_reserve_exact(shard_count)
            .map_err(|_| StoreError::Allocation)?;
        occupancy.resize(shard_count, 0);
        Ok(Self {
            slots,
            occupancy,
            slots_per_shard,
            mixer,
        })
    }
    pub fn shard_count(&self) -> usize {
        self.occupancy.len()
    }
    pub fn slots_per_shard(&self) -> usize {
        self.slots_per_shard
    }
    pub fn occupancy(&self) -> &[usize] {
        &self.occupancy
    }
    pub fn slots(&self) -> &[IndexSlot] {
        &self.slots
    }
    pub fn allocated_bytes(&self) -> usize {
        size_of::<Self>()
            + self.slots.capacity() * size_of::<IndexSlot>()
            + self.occupancy.capacity() * size_of::<usize>()
    }

    pub fn shard_for(&self, key: PackedKey) -> usize {
        (self.mixer.mix(key.raw()) as usize) & (self.shard_count() - 1)
    }

    pub fn slot(&self, shard: usize, slot: usize) -> Option<IndexSlot> {
        if shard >= self.shard_count() || slot >= self.slots_per_shard {
            return None;
        }
        Some(self.slots[shard * self.slots_per_shard + slot])
    }
    /// Slot numbering is local to the selected shard. Tentative placements
    /// take precedence over committed empty cells during prepare.
    pub fn probe(&self, key: PackedKey, reserved: &[Placement]) -> Probe {
        let hash = self.mixer.mix(key.raw());
        let shard = self.shard_for(key);
        let mut slot =
            ((hash >> self.shard_count().trailing_zeros()) % self.slots_per_shard as u64) as usize;
        let base = shard * self.slots_per_shard;
        let mut collisions = 0;
        for probes in 1..=self.slots_per_shard {
            let committed = self.slots[base + slot];
            let candidate = if committed.key == 0 {
                reserved
                    .iter()
                    .find(|p| p.shard == shard && p.slot == slot)
                    .map_or(committed, |p| p.entry)
            } else {
                committed
            };
            if candidate.key == 0 {
                return Probe {
                    shard,
                    outcome: ProbeOutcome::Vacant { slot },
                    probes,
                    collisions,
                };
            }
            if candidate.key == key.raw() {
                return Probe {
                    shard,
                    outcome: ProbeOutcome::Hit {
                        slot,
                        descriptor: candidate.descriptor,
                    },
                    probes,
                    collisions,
                };
            }
            collisions += 1;
            slot = (slot + 1) % self.slots_per_shard;
        }
        Probe {
            shard,
            outcome: ProbeOutcome::Exhausted,
            probes: self.slots_per_shard,
            collisions,
        }
    }
    /// Price one new row in that shard, including earlier tentative rows.
    /// Exactly 80% load fits. Warning begins at 70%, never using floats.
    pub fn check_insert(
        &self,
        shard: usize,
        reserved: &[Placement],
    ) -> Result<LoadWarning, StoreError> {
        let committed = *self
            .occupancy
            .get(shard)
            .ok_or(StoreError::Invalid("invalid shard"))?;
        let reserved_count = reserved.iter().filter(|p| p.shard == shard).count();
        let projected = committed
            .checked_add(reserved_count)
            .and_then(|v| v.checked_add(1))
            .ok_or(StoreError::Numeric("shard occupancy"))?;
        let capacity = self.slots_per_shard as u128;
        if (projected as u128) * 10 > capacity * 8 {
            return Err(StoreError::Capacity {
                component: "index",
                shard: Some(shard),
                required: projected as u64,
                available: (capacity * 8 / 10) as u64,
            });
        }
        Ok(if (projected as u128) * 10 >= capacity * 7 {
            LoadWarning::Warn
        } else {
            LoadWarning::Normal
        })
    }
    /// Validate and insert one exact-key row, for simple callers and fixtures.
    /// Reinserting an identical key/descriptor is an idempotent no-op.
    pub fn insert(&mut self, key: PackedKey, descriptor: u64) -> Result<LoadWarning, StoreError> {
        let probe = self.probe(key, &[]);
        match probe.outcome {
            ProbeOutcome::Vacant { slot } => {
                let warning = self.check_insert(probe.shard, &[])?;
                self.publish(Placement {
                    shard: probe.shard,
                    slot,
                    entry: IndexSlot {
                        key: key.raw(),
                        descriptor,
                    },
                });
                Ok(warning)
            }
            ProbeOutcome::Hit {
                descriptor: prior, ..
            } if prior == descriptor => Ok(LoadWarning::Normal),
            ProbeOutcome::Hit { .. } => {
                Err(StoreError::Invalid("existing index descriptor mismatch"))
            }
            ProbeOutcome::Exhausted => Err(StoreError::Capacity {
                component: "index",
                shard: Some(probe.shard),
                required: self.slots_per_shard as u64 + 1,
                available: self.slots_per_shard as u64,
            }),
        }
    }

    /// The arena calls this only after all probes, load thresholds and
    /// generation checks have succeeded and publication is infallible.
    pub(crate) fn publish(&mut self, placement: Placement) {
        let index = placement.shard * self.slots_per_shard + placement.slot;
        if self.slots[index].key == 0 {
            self.occupancy[placement.shard] += 1;
        }
        self.slots[index] = placement.entry;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(value: u64) -> PackedKey {
        PackedKey::pack(value, 0, 0, 0, [169, 4, 4, 4]).unwrap()
    }
    #[test]
    fn probe_wraps_and_reports_exhausted_cycle() {
        let mut index = ShardIndex::new(1, 3, Mixer::Constant).unwrap();
        // Direct publication here deliberately bypasses production load limits
        // to exercise a full index, a defensive decoding/probing fixture.
        for value in 1..=3 {
            let probe = index.probe(key(value), &[]);
            let ProbeOutcome::Vacant { slot } = probe.outcome else {
                panic!("expected vacant")
            };
            index.publish(Placement {
                shard: 0,
                slot,
                entry: IndexSlot {
                    key: key(value).raw(),
                    descriptor: value,
                },
            });
        }
        let missing = index.probe(key(4), &[]);
        assert_eq!(missing.outcome, ProbeOutcome::Exhausted);
        assert_eq!(missing.probes, 3);
        assert_eq!(missing.collisions, 3);
        assert_eq!(
            index.probe(key(3), &[]).outcome,
            ProbeOutcome::Hit {
                slot: 2,
                descriptor: 3
            }
        );
        // Stable mixer start order should also wrap with a collision chain.
        let mut stable = ShardIndex::new(1, 3, Mixer::Stable).unwrap();
        let mut keys = (1..=100)
            .filter(|&v| stable.mixer.mix(key(v).raw()) % 3 == 2)
            .map(key);
        let first = keys.next().unwrap();
        let second = keys.next().unwrap();
        assert_eq!(
            stable.probe(first, &[]).outcome,
            ProbeOutcome::Vacant { slot: 2 }
        );
        stable.insert(first, 1).unwrap();
        assert_eq!(
            stable.probe(second, &[]).outcome,
            ProbeOutcome::Vacant { slot: 0 }
        );
    }
}
