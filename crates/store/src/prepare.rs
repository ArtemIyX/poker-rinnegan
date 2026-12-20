//! Undo-free, generation-bound preparation. Publication only writes reserved slots.
use std::{
    mem::size_of,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    PackedKey, PrefixPlan, StoreError,
    arena::{ActionToken, Descriptor, MAX_WIDTH, ProbeStats, ResidentStore},
    capacity::{add, check, product},
    layout::{LayoutGrowth, StagedLayout},
    shard::{IndexSlot, Placement, ProbeOutcome},
};

pub use crate::arena::Update;

#[derive(Clone, Copy)]
struct Ordered {
    shard: usize,
    key: PackedKey,
    visit: usize,
}

struct Write {
    offset: usize,
    width: usize,
    values: [f64; MAX_WIDTH],
    layout: StagedLayout,
    placement: Option<Placement>,
}

/// Exclusive merge reservation. Dropping a refused, abandoned or consumed
/// batch releases the reservation only after its resident scratch is dropped.
struct Reservation(Arc<AtomicBool>);

impl Reservation {
    fn acquire(flag: &Arc<AtomicBool>) -> Result<Self, StoreError> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| StoreError::Invalid("resident preparation already outstanding"))?;
        Ok(Self(Arc::clone(flag)))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Private complete write set; callers cannot alter reserved locations or counters.
pub struct PreparedBatch {
    instance: u64,
    generation: u64,
    pass: u64,
    generation_after: u64,
    pass_after: u64,
    prefixes: PrefixPlan,
    writes: Vec<Write>,
    layout_growth: LayoutGrowth,
    next_slot: usize,
    rows_after: usize,
    new_rows: [u64; 4],
    stats: ProbeStats,
    scratch: usize,
    // Last field so default drop releases the reservation after its buffers.
    _reservation: Reservation,
}

impl PreparedBatch {
    pub fn new_rows_by_street(&self) -> [u64; 4] {
        self.new_rows
    }
    pub const fn scratch_bytes(&self) -> usize {
        self.scratch
    }

    pub const fn rows_after(&self) -> usize {
        self.rows_after
    }

    pub const fn slots_after(&self) -> usize {
        self.next_slot
    }
}

/// R0 reduction starts at +0, adds deltas in visit order, then adds prior once.
/// Import uses absolute finite bits instead of arithmetic, preserving -0.
pub(crate) fn prepare(
    store: &ResidentStore,
    updates: &[Update],
    expected_generation: u64,
    expected_pass: u64,
    absolute: bool,
) -> Result<PreparedBatch, StoreError> {
    prepare_batch(
        store,
        updates,
        expected_generation,
        expected_pass,
        Preparation::Pass { absolute },
    )
}

pub(crate) fn prepare_epoch(
    store: &ResidentStore,
    updates: &[Update],
    expected_generation: u64,
    expected_pass: u64,
    pass_count: u64,
    worker_stats: ProbeStats,
    input_bytes: usize,
) -> Result<PreparedBatch, StoreError> {
    if pass_count == 0 {
        return Err(StoreError::Invalid("empty epoch"));
    }
    let mut minimum_input = product(updates.len(), size_of::<Update>())?;
    for update in updates {
        for bytes in [
            product(update.key.path.capacity(), size_of::<crate::Edge>())?,
            product(update.actions.capacity(), size_of::<ActionToken>())?,
            product(update.deltas.capacity(), size_of::<f64>())?,
        ] {
            minimum_input = add(minimum_input, bytes)?;
        }
    }
    let input_bytes = input_bytes.max(minimum_input);
    prepare_batch(
        store,
        updates,
        expected_generation,
        expected_pass,
        Preparation::Epoch {
            pass_count,
            worker_stats,
            input_bytes,
        },
    )
}

enum Preparation {
    Pass {
        absolute: bool,
    },
    Epoch {
        pass_count: u64,
        worker_stats: ProbeStats,
        input_bytes: usize,
    },
}

/// In the adjacent-pair tree an odd final element is carried forward.
/// Each complete left subtree has a power of two leaves. Splitting at
/// that boundary reproduces the tree without temporary summation storage.
fn adjacent_pair_tree(
    ordered: &[Ordered],
    updates: &[Update],
    action: usize,
) -> Result<f64, StoreError> {
    if ordered.len() == 1 {
        return Ok(updates[ordered[0].visit].deltas[action]);
    }
    let split = 1 << (ordered.len() - 1).ilog2();
    let (left, right) = ordered.split_at(split);
    let sum =
        adjacent_pair_tree(left, updates, action)? + adjacent_pair_tree(right, updates, action)?;
    if !sum.is_finite() {
        return Err(StoreError::Numeric("reduced regret"));
    }
    Ok(sum)
}

fn prepare_batch(
    store: &ResidentStore,
    updates: &[Update],
    expected_generation: u64,
    expected_pass: u64,
    preparation: Preparation,
) -> Result<PreparedBatch, StoreError> {
    let (absolute, epoch, pass_count, initial_stats, input_bytes) = match preparation {
        Preparation::Pass { absolute } => (absolute, false, 1, ProbeStats::default(), 0),
        Preparation::Epoch {
            pass_count,
            worker_stats,
            input_bytes,
        } => (false, true, pass_count, worker_stats, input_bytes),
    };
    if expected_generation != store.generation || expected_pass != store.next_pass {
        return Err(StoreError::Stale);
    }
    let reservation = Reservation::acquire(&store.preparation)?;
    let generation_after = expected_generation
        .checked_add(1)
        .ok_or(StoreError::Numeric("generation"))?;
    let pass_after = expected_pass
        .checked_add(pass_count)
        .ok_or(StoreError::Numeric("next pass"))?;
    let count = updates.len();
    let unit = size_of::<&[crate::Edge]>()
        + size_of::<Ordered>()
        + size_of::<Placement>()
        + size_of::<Write>();
    let base = add(
        add(product(count, unit)?, size_of::<PreparedBatch>())?,
        input_bytes,
    )?;
    check("merge", base, store.limits.ledger.merge)?;
    let mut paths = Vec::new();
    paths
        .try_reserve_exact(count)
        .map_err(|_| StoreError::Allocation)?;
    for change in updates {
        store.validate_key(&change.key)?;
        ActionToken::validate(&change.actions)?;
        if change.actions.len() != change.deltas.len()
            || change.deltas.iter().any(|value| !value.is_finite())
        {
            return Err(StoreError::Numeric("invalid staged delta"));
        }
        paths.push(change.key.path.as_slice());
    }
    let mut ordered = Vec::new();
    ordered
        .try_reserve_exact(count)
        .map_err(|_| StoreError::Allocation)?;
    let mut reserved = Vec::new();
    reserved
        .try_reserve_exact(count)
        .map_err(|_| StoreError::Allocation)?;
    let mut writes = Vec::new();
    writes
        .try_reserve_exact(count)
        .map_err(|_| StoreError::Allocation)?;
    let mut fixed = add(size_of::<PreparedBatch>(), input_bytes)?;
    for bytes in [
        product(paths.capacity(), size_of::<&[crate::Edge]>())?,
        product(ordered.capacity(), size_of::<Ordered>())?,
        product(reserved.capacity(), size_of::<Placement>())?,
        product(writes.capacity(), size_of::<Write>())?,
    ] {
        fixed = add(fixed, bytes)?;
    }
    check("merge", fixed, store.limits.ledger.merge)?;
    let prefixes = store
        .prefixes
        .prepare_paths(&paths, store.limits.ledger.merge - fixed)?;
    let scratch = add(fixed, prefixes.allocation_bytes())?;
    check("merge", scratch, store.limits.ledger.merge)?;
    for (visit, (change, &history)) in updates.iter().zip(prefixes.ids()).enumerate() {
        let key = PackedKey::pack(
            history,
            change.key.bucket,
            change.key.actor,
            change.key.street,
            store.namespace.buckets,
        )?;
        ordered.push(Ordered {
            shard: store.index.shard_for(key),
            key,
            visit,
        });
    }
    ordered.sort_unstable_by_key(|item| (item.shard, item.key.raw(), item.visit));
    let mut cursor = 0;
    let mut next_slot = store.used;
    let mut new_rows = [0u64; 4];
    let mut stats = initial_stats;
    while cursor < ordered.len() {
        let start = cursor;
        let item = ordered[start];
        let key = item.key;
        let first = &updates[item.visit];
        let actions = &first.actions;
        let width = actions.len();
        let mut values = [0.0f64; MAX_WIDTH];
        while cursor < ordered.len() && ordered[cursor].key == key {
            let change = &updates[ordered[cursor].visit];
            if actions != &change.actions {
                return Err(StoreError::Invalid("inconsistent staged action layout"));
            }
            if absolute {
                if cursor != start {
                    return Err(StoreError::Invalid("duplicate imported key"));
                }
                values[..width].copy_from_slice(&change.deltas);
            } else if !epoch {
                for (value, delta) in values[..width].iter_mut().zip(&change.deltas) {
                    *value += *delta;
                    if !value.is_finite() {
                        return Err(StoreError::Numeric("reduced regret"));
                    }
                }
            }
            cursor += 1;
        }
        if epoch {
            for (action, value) in values[..width].iter_mut().enumerate() {
                *value = adjacent_pair_tree(&ordered[start..cursor], updates, action)?;
            }
        }
        let probe = store.index.probe(key, &reserved);
        let hit = matches!(probe.outcome, ProbeOutcome::Hit { .. });
        stats.record(probe.probes, probe.collisions, hit)?;
        let (offset, placement) = match probe.outcome {
            ProbeOutcome::Hit { slot, descriptor } => {
                if absolute {
                    return Err(StoreError::Invalid("import requires fresh rows"));
                }
                let span = store.existing_span(probe.shard, slot, descriptor, actions)?;
                let offset = span.start;
                for (value, old) in values[..width].iter_mut().zip(&store.payload[span]) {
                    *value += *old;
                    if !value.is_finite() {
                        return Err(StoreError::Numeric("cumulative regret"));
                    }
                }
                (offset, None)
            }
            ProbeOutcome::Vacant { slot } => {
                if epoch {
                    // Uninitialized rows have previous regret +0 for every action.
                    for value in &mut values[..width] {
                        *value += 0.0;
                    }
                }
                store.index.check_insert(probe.shard, &reserved)?;
                let offset = next_slot;
                next_slot = next_slot
                    .checked_add(width)
                    .ok_or(StoreError::Numeric("payload cursor"))?;
                check("payload", next_slot, store.limits.payload_slots)?;
                let desc = Descriptor::pack(offset, width)?;
                let placement = Placement {
                    shard: item.shard,
                    slot,
                    entry: IndexSlot {
                        key: key.raw(),
                        descriptor: desc.raw(),
                    },
                };
                reserved.push(placement);
                let street = usize::from(key.street());
                new_rows[street] = new_rows[street]
                    .checked_add(1)
                    .ok_or(StoreError::Numeric("new row count"))?;
                (offset, Some(placement))
            }
            ProbeOutcome::Exhausted => {
                return Err(StoreError::Capacity {
                    component: "index",
                    shard: Some(probe.shard),
                    required: store.limits.slots_per_shard as u64 + 1,
                    available: store.limits.slots_per_shard as u64,
                });
            }
        };
        let layout = StagedLayout::new(store.limits.action_layout, actions)?;
        writes.push(Write {
            offset,
            width,
            values,
            layout,
            placement,
        });
    }
    let rows_after = store
        .rows
        .checked_add(reserved.len())
        .ok_or(StoreError::Numeric("row count"))?;
    // All layout slab allocation and accounting precede publication.
    let layout_growth =
        store.prepare_layout_growth(next_slot, store.limits.ledger.merge - scratch)?;
    let scratch = add(scratch, layout_growth.scratch)?;
    // Probe arithmetic also checked before any publication.
    store.stats.get().checked_add(stats)?;
    Ok(PreparedBatch {
        instance: store.instance,
        generation: store.generation,
        pass: store.next_pass,
        generation_after,
        pass_after,
        prefixes,
        writes,
        layout_growth,
        next_slot,
        rows_after,
        new_rows,
        stats,
        scratch,
        _reservation: reservation,
    })
}

pub(crate) fn commit(store: &mut ResidentStore, batch: PreparedBatch) -> Result<(), StoreError> {
    if batch.instance != store.instance
        || batch.generation != store.generation
        || batch.pass != store.next_pass
    {
        return Err(StoreError::Stale);
    }
    store.prefixes.validate_plan(&batch.prefixes)?;
    let stats = store.stats.get().checked_add(batch.stats)?;
    // From here no allocation, sorting, fallible arithmetic or external I/O.
    // The exclusive store borrow and private write set make intermediate states invisible.
    store.prefixes.publish(batch.prefixes);
    store.publish_layout_growth(batch.layout_growth);
    for write in batch.writes {
        store.payload[write.offset..write.offset + write.width]
            .copy_from_slice(&write.values[..write.width]);
        if let Some(placement) = write.placement {
            let flat = store.flat_slot(placement.shard, placement.slot);
            let desc = Descriptor::decode(placement.entry.descriptor).expect("prepared descriptor");
            store.layouts.publish(flat, desc, write.layout);
            store.index.publish(placement);
        }
    }
    store.used = batch.next_slot;
    store.rows = batch.rows_after;
    store.generation = batch.generation_after;
    store.next_pass = batch.pass_after;
    store.peak_merge = store.peak_merge.max(batch.scratch);
    store.stats.set(stats);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LogicalKey, ROOT};

    fn reduce(literals: &[f64]) -> Result<f64, StoreError> {
        let packed = PackedKey::pack(ROOT, 0, 0, 0, [169, 4, 4, 4]).unwrap();
        let updates: Vec<_> = literals
            .iter()
            .map(|&delta| Update {
                key: LogicalKey {
                    path: vec![],
                    actor: 0,
                    street: 0,
                    bucket: 0,
                },
                actions: vec![],
                deltas: vec![delta],
            })
            .collect();
        let ordered: Vec<_> = (0..updates.len())
            .map(|visit| Ordered {
                shard: 0,
                key: packed,
                visit,
            })
            .collect();
        adjacent_pair_tree(&ordered, &updates, 0)
    }

    #[test]
    fn literal_adjacent_pair_vectors() {
        for (input, expected) in [
            (&[9.0][..], 9.0),
            (&[1e16, 1.0, -1e16, 1.0][..], 0.0),
            (&[1e16, 1.0, -1e16, 1.0, 1.0][..], 1.0),
            (&[1e16, -1e16, 1e16, -1e16, 1e16, -1e16, 3.0][..], 3.0),
            (&[-0.0, -0.0, -0.0][..], -0.0),
            (&[-0.0, 0.0, -0.0][..], 0.0),
        ] {
            assert_eq!(reduce(input).unwrap().to_bits(), f64::to_bits(expected));
        }
        assert!(matches!(
            reduce(&[f64::MAX, f64::MAX, -f64::MAX, -f64::MAX]),
            Err(StoreError::Numeric("reduced regret"))
        ));
    }
}
