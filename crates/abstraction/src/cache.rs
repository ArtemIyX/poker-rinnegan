//! Bounded deterministic assignment caching and deal-local reuse.
use std::mem::size_of;

use crate::{
    CanonicalKey, CardInput,
    artifact::{ArtifactError, Assignment, VerifiedArtifact},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    artifact: [u8; 32],
    canonical: CanonicalKey,
}

impl Key {
    fn index(self, len: usize) -> usize {
        let mut hash = blake3::Hasher::new();
        hash.update(&self.artifact);
        hash.update(self.canonical.as_bytes());
        let index = u64::from_le_bytes(
            hash.finalize().as_bytes()[..8]
                .try_into()
                .expect("eight bytes"),
        );
        (index % len as u64) as usize
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    key: Key,
    assignment: Assignment,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub deal_hits: u64,
    /// Allocated hash table capacity, including metadata and unused slots.
    pub bytes: usize,
    pub entries: usize,
    pub recompute_misses: u64,
    pub miss_compute_nanos: u64,
    pub feature_nanos: u64,
    pub center_nanos: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct CachedAssignment {
    pub assignment: Assignment,
    pub hit: bool,
}

#[derive(Debug)]
pub struct AssignmentCache {
    table: Vec<Option<Entry>>,
    capacity: usize,
    len: usize,
    next_evict: usize,
    deal: [Option<Entry>; 4],
    stats: CacheStats,
    profile: bool,
    deal_local_only: bool,
}

impl AssignmentCache {
    /// Each logical entry reserves two physical slots, limiting load to 50%.
    pub const fn slot_bytes() -> usize {
        2 * size_of::<Option<Entry>>()
    }

    /// The heap table has a strict byte ceiling. Inline deal-local slots are
    /// part of the caller's fixed scratch reservation rather than heap storage.
    pub fn new(byte_budget: usize) -> Result<Self, ArtifactError> {
        let capacity = byte_budget / Self::slot_bytes();
        let physical = capacity * 2;
        let mut table = Vec::new();
        table
            .try_reserve_exact(physical)
            .map_err(|_| ArtifactError::Budget)?;
        let bytes = table
            .capacity()
            .checked_mul(size_of::<Option<Entry>>())
            .ok_or(ArtifactError::Budget)?;
        if bytes > byte_budget {
            return Err(ArtifactError::Budget);
        }
        table.resize(physical, None);
        Ok(Self {
            table,
            capacity,
            len: 0,
            next_evict: 0,
            deal: [None; 4],
            profile: false,
            deal_local_only: false,
            stats: CacheStats {
                bytes,
                ..CacheStats::default()
            },
        })
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            entries: self.len,
            ..self.stats
        }
    }

    pub fn set_profile(&mut self, profile: bool) {
        self.profile = profile;
    }

    pub fn profiling(&self) -> bool {
        self.profile
    }

    /// An execution-only experiment retaining the four inline deal entries
    /// with the heap assignment table disabled.
    pub fn set_deal_local_only(&mut self, enabled: bool) -> Result<(), ArtifactError> {
        if enabled && self.capacity != 0 {
            return Err(ArtifactError::Invalid(
                "deal-local-only requires an empty assignment table",
            ));
        }
        self.deal_local_only = enabled;
        Ok(())
    }

    pub fn deal_local_only(&self) -> bool {
        self.deal_local_only
    }

    /// Begin an epoch with fresh telemetry and no deal-local entries. The
    /// bounded table may retain pure, artifact-keyed assignments across epochs.
    pub fn begin_epoch(&mut self, retain: bool) {
        self.clear_deal();
        if !retain {
            self.table.fill(None);
            self.len = 0;
            self.next_evict = 0;
        }
        self.stats = CacheStats {
            bytes: self.stats.bytes,
            ..CacheStats::default()
        };
    }

    /// Call when beginning a new sampled deal or changing the acting hand.
    pub fn clear_deal(&mut self) {
        self.deal.fill(None);
    }

    fn locate(&self, key: Key) -> usize {
        let mut index = key.index(self.table.len());
        while self.table[index].is_some_and(|entry| entry.key != key) {
            index = (index + 1) % self.table.len();
        }
        index
    }

    fn insert(&mut self, entry: Entry) {
        let index = self.locate(entry.key);
        self.table[index] = Some(entry);
    }

    fn evict(&mut self) {
        // Deterministic round-robin scan of occupied physical slots.
        while self.table[self.next_evict].is_none() {
            self.next_evict = (self.next_evict + 1) % self.table.len();
        }
        self.table[self.next_evict] = None;
        self.next_evict = (self.next_evict + 1) % self.table.len();
        // Reinsert the following probe cluster so deletion cannot hide keys.
        let mut index = self.next_evict;
        while let Some(entry) = self.table[index].take() {
            self.insert(entry);
            index = (index + 1) % self.table.len();
        }
        self.len -= 1;
        self.stats.evictions += 1;
    }

    pub fn assign(
        &mut self,
        model: &VerifiedArtifact,
        input: &CardInput,
    ) -> Result<CachedAssignment, ArtifactError> {
        let key = Key {
            artifact: model.identity(),
            canonical: input.canonical(),
        };
        let street = input.street().visible_count();
        let deal_index = match street {
            0 => 0,
            3 => 1,
            4 => 2,
            _ => 3,
        };
        if let Some(entry) = self.deal[deal_index].filter(|entry| entry.key == key) {
            self.stats.deal_hits += 1;
            return Ok(CachedAssignment {
                assignment: entry.assignment,
                hit: true,
            });
        }
        if self.capacity != 0
            && let Some(entry) = self.table[self.locate(key)]
        {
            self.stats.hits += 1;
            self.deal[deal_index] = Some(entry);
            return Ok(CachedAssignment {
                assignment: entry.assignment,
                hit: true,
            });
        }
        let assignment = if self.profile {
            let start = std::time::Instant::now();
            let (assignment, feature, center) = model.assign_profiled(input)?;
            self.stats.miss_compute_nanos +=
                u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.stats.feature_nanos += feature;
            self.stats.center_nanos += center;
            self.stats.recompute_misses += 1;
            assignment
        } else {
            model.assign(input)?
        };
        self.stats.misses += 1;
        let entry = Entry { key, assignment };
        if self.capacity != 0 {
            if self.len == self.capacity {
                self.evict();
            }
            self.insert(entry);
            self.len += 1;
        }
        self.deal[deal_index] = Some(entry);
        Ok(CachedAssignment {
            assignment,
            hit: false,
        })
    }
}
