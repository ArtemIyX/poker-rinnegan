//! Undo-free, generation-bound preparation. Publication only writes reserved slots.
use std::{
    mem::size_of,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::{Deserialize, Serialize};

use crate::{
    F32EpochStats, IntegerEpochStats, LogicalKey, PackedKey, PrefixPlan, RegretFormat, StoreError,
    arena::{ActionToken, Descriptor, MAX_WIDTH, Payload, ProbeStats, RegretView, ResidentStore},
    capacity::{add, check, product},
    checked_f32_conversion, checked_f32_update, checked_integer_update,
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

struct Write<T> {
    offset: usize,
    width: usize,
    evaluated: u8,
    values: [T; MAX_WIDTH],
    layout: StagedLayout,
    placement: Option<Placement>,
}

enum PreparedWrites {
    F64(Vec<Write<f64>>),
    F32(Vec<Write<f32>>),
    I32(Vec<Write<i32>>),
}

impl PreparedWrites {
    fn element_bytes(format: RegretFormat) -> usize {
        match format {
            RegretFormat::F64 | RegretFormat::DiscountedF64 => size_of::<Write<f64>>(),
            RegretFormat::F32 => size_of::<Write<f32>>(),
            RegretFormat::I32 { .. } => size_of::<Write<i32>>(),
        }
    }

    fn new(format: RegretFormat, count: usize) -> Result<Self, StoreError> {
        fn reserve<T>(count: usize) -> Result<Vec<Write<T>>, StoreError> {
            let mut values = Vec::new();
            values
                .try_reserve_exact(count)
                .map_err(|_| StoreError::Allocation)?;
            Ok(values)
        }
        Ok(match format {
            RegretFormat::F64 | RegretFormat::DiscountedF64 => Self::F64(reserve(count)?),
            RegretFormat::F32 => Self::F32(reserve(count)?),
            RegretFormat::I32 { .. } => Self::I32(reserve(count)?),
        })
    }

    fn allocated_bytes(&self) -> Result<usize, StoreError> {
        match self {
            Self::F64(writes) => product(writes.capacity(), size_of::<Write<f64>>()),
            Self::F32(writes) => product(writes.capacity(), size_of::<Write<f32>>()),
            Self::I32(writes) => product(writes.capacity(), size_of::<Write<i32>>()),
        }
    }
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

/// One reduced epoch contribution vector. Records are released only after commit.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AggregateTrace {
    pub key: LogicalKey,
    pub actions: Vec<ActionToken>,
    pub aggregate_bits: Vec<u64>,
    /// Raw contributions in canonical visit-major, action-minor order.
    /// Older aggregate-only traces omit this field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contribution_bits: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contribution_masks: Vec<u8>,
    pub multiplicity: usize,
    pub generation: u64,
    pub next_pass: u64,
    pub pass_count: u64,
}

/// Private complete write set; callers cannot alter reserved locations or counters.
pub struct PreparedBatch {
    instance: u64,
    generation: u64,
    pass: u64,
    generation_after: u64,
    pass_after: u64,
    prefixes: PrefixPlan,
    writes: PreparedWrites,
    timestamp_updates: Vec<(usize, u32)>,
    layout_growth: LayoutGrowth,
    trace: Vec<AggregateTrace>,
    integer_epoch: Option<[IntegerEpochStats; 4]>,
    f32_epoch: Option<[F32EpochStats; 4]>,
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
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_epoch(
    store: &ResidentStore,
    updates: &[Update],
    expected_generation: u64,
    expected_pass: u64,
    pass_count: u64,
    worker_stats: ProbeStats,
    input_bytes: usize,
    trace_limit_bytes: usize,
    masks: Option<&[u8]>,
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
    if let Some(masks) = masks {
        minimum_input = add(minimum_input, masks.len())?;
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
            trace_limit_bytes,
        },
        masks,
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
        trace_limit_bytes: usize,
    },
}

/// In the adjacent-pair tree an odd final element is carried forward.
/// Each complete left subtree has a power of two leaves. Splitting at
/// that boundary reproduces the tree without temporary summation storage.
fn adjacent_pair_sum(ordered: &[Ordered], updates: &[Update], action: usize) -> f64 {
    if ordered.len() == 1 {
        return updates[ordered[0].visit].deltas[action];
    }
    let split = 1 << (ordered.len() - 1).ilog2();
    let (left, right) = ordered.split_at(split);
    adjacent_pair_sum(left, updates, action) + adjacent_pair_sum(right, updates, action)
}

fn adjacent_pair_tree(
    ordered: &[Ordered],
    updates: &[Update],
    action: usize,
) -> Result<f64, StoreError> {
    let sum = adjacent_pair_sum(ordered, updates, action);
    if !sum.is_finite() {
        return Err(StoreError::Numeric("reduced regret"));
    }
    Ok(sum)
}

/// Reduce only present leaves, carrying an odd final leaf as in the
/// unmasked adjacent-pair tree. No omitted leaf supplies a synthetic zero.
#[allow(clippy::assign_op_pattern)] // preserve left-to-right tree operands
fn masked_sum(
    ordered: &[Ordered],
    updates: &[Update],
    masks: &[u8],
    action: usize,
) -> Result<Option<f64>, StoreError> {
    let mut levels = [None; usize::BITS as usize];
    for item in ordered {
        if masks[item.visit] & (1u8 << action) == 0 {
            continue;
        }
        let mut value = updates[item.visit].deltas[action];
        for level in &mut levels {
            if let Some(left) = level.take() {
                value = left + value;
            } else {
                *level = Some(value);
                break;
            }
        }
    }
    let mut sum = None;
    for left in levels.into_iter().flatten() {
        sum = Some(sum.map_or(left, |right| left + right));
    }
    if sum.is_some_and(|value: f64| !value.is_finite()) {
        return Err(StoreError::Numeric("reduced regret"));
    }
    Ok(sum)
}

#[allow(clippy::assign_op_pattern)] // preserve prior-plus-delta order for R2
fn prepare_batch(
    store: &ResidentStore,
    updates: &[Update],
    expected_generation: u64,
    expected_pass: u64,
    preparation: Preparation,
    masks: Option<&[u8]>,
) -> Result<PreparedBatch, StoreError> {
    let (absolute, epoch, pass_count, initial_stats, input_bytes, trace_limit_bytes) =
        match preparation {
            Preparation::Pass { absolute } => (absolute, false, 1, ProbeStats::default(), 0, 0),
            Preparation::Epoch {
                pass_count,
                worker_stats,
                input_bytes,
                trace_limit_bytes,
            } => (
                false,
                true,
                pass_count,
                worker_stats,
                input_bytes,
                trace_limit_bytes,
            ),
        };
    if expected_generation != store.generation || expected_pass != store.next_pass {
        return Err(StoreError::Stale);
    }
    let format = store.regret_format();
    if masks.is_some_and(|masks| masks.len() != updates.len() || format != RegretFormat::F64) {
        return Err(StoreError::Invalid("masked epoch format or count"));
    }
    if format == RegretFormat::DiscountedF64 && !epoch {
        return Err(StoreError::Invalid(
            "discounted regret requires epoch preparation",
        ));
    }
    if !epoch && !absolute {
        match format {
            RegretFormat::F64 | RegretFormat::DiscountedF64 => {}
            RegretFormat::F32 => {
                return Err(StoreError::Invalid("f32 regret requires epoch preparation"));
            }
            RegretFormat::I32 { .. } => {
                return Err(StoreError::Invalid(
                    "integer regret requires epoch preparation",
                ));
            }
        }
    }
    if format == RegretFormat::F32 {
        format.validate()?;
    }
    let reservation = Reservation::acquire(&store.preparation)?;
    let generation_after = expected_generation
        .checked_add(1)
        .ok_or(StoreError::Numeric("generation"))?;
    let discount_epoch = if format == RegretFormat::DiscountedF64 {
        Some(u32::try_from(generation_after).map_err(|_| StoreError::Numeric("discount epoch"))?)
    } else {
        None
    };
    let pass_after = expected_pass
        .checked_add(pass_count)
        .ok_or(StoreError::Numeric("next pass"))?;
    let count = updates.len();
    let unit = size_of::<&[crate::Edge]>()
        + size_of::<Ordered>()
        + size_of::<Placement>()
        + PreparedWrites::element_bytes(format)
        + usize::from(discount_epoch.is_some()) * size_of::<(usize, u32)>();
    let base = add(
        add(product(count, unit)?, size_of::<PreparedBatch>())?,
        input_bytes,
    )?;
    check("merge", base, store.limits.ledger.merge)?;
    let mut paths = Vec::new();
    paths
        .try_reserve_exact(count)
        .map_err(|_| StoreError::Allocation)?;
    for (visit, change) in updates.iter().enumerate() {
        store.validate_key(&change.key)?;
        ActionToken::validate(&change.actions)?;
        if change.actions.len() != change.deltas.len()
            || (matches!(format, RegretFormat::F64 | RegretFormat::DiscountedF64)
                && change.deltas.iter().any(|value| !value.is_finite()))
            || masks.is_some_and(|masks| {
                masks[visit] == 0 || (masks[visit] >> change.actions.len()) != 0
            })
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
    let mut writes = PreparedWrites::new(format, count)?;
    let mut timestamp_updates = Vec::new();
    if discount_epoch.is_some() {
        timestamp_updates
            .try_reserve_exact(count)
            .map_err(|_| StoreError::Allocation)?;
    }
    let mut fixed = add(size_of::<PreparedBatch>(), input_bytes)?;
    for bytes in [
        product(paths.capacity(), size_of::<&[crate::Edge]>())?,
        product(ordered.capacity(), size_of::<Ordered>())?,
        product(reserved.capacity(), size_of::<Placement>())?,
        writes.allocated_bytes()?,
        product(timestamp_updates.capacity(), size_of::<(usize, u32)>())?,
    ] {
        fixed = add(fixed, bytes)?;
    }
    check("merge", fixed, store.limits.ledger.merge)?;
    let prefixes = store
        .prefixes
        .prepare_paths(&paths, store.limits.ledger.merge - fixed)?;
    let mut scratch = add(fixed, prefixes.allocation_bytes())?;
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
    let mut trace = Vec::new();
    let mut trace_bytes = 0;
    if trace_limit_bytes != 0 && !ordered.is_empty() {
        let distinct = 1 + ordered
            .windows(2)
            .filter(|pair| pair[0].key != pair[1].key)
            .count();
        let requested = product(distinct, size_of::<AggregateTrace>())?;
        check("numeric trace", requested, trace_limit_bytes)?;
        check("merge", add(scratch, requested)?, store.limits.ledger.merge)?;
        trace
            .try_reserve_exact(distinct)
            .map_err(|_| StoreError::Allocation)?;
        trace_bytes = product(trace.capacity(), size_of::<AggregateTrace>())?;
        scratch = add(scratch, trace_bytes)?;
        check("numeric trace", trace_bytes, trace_limit_bytes)?;
        check("merge", scratch, store.limits.ledger.merge)?;
    }
    let mut cursor = 0;
    let mut next_slot = store.used;
    let mut new_rows = [0u64; 4];
    let mut stats = initial_stats;
    let mut integer_epoch =
        matches!(format, RegretFormat::I32 { .. }).then_some([IntegerEpochStats::default(); 4]);
    let mut f32_epoch = (format == RegretFormat::F32).then_some([F32EpochStats::default(); 4]);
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
        let mut evaluated = (1u8 << width) - 1;
        let omitted = masks.filter(|masks| {
            ordered[start..cursor]
                .iter()
                .any(|entry| masks[entry.visit] != evaluated)
        });
        if epoch {
            for (action, value) in values[..width].iter_mut().enumerate() {
                if let Some(masks) = omitted {
                    if let Some(sum) = masked_sum(&ordered[start..cursor], updates, masks, action)?
                    {
                        *value = sum;
                    } else {
                        evaluated &= !(1u8 << action);
                    }
                    continue;
                }
                *value = match format {
                    RegretFormat::F64 | RegretFormat::DiscountedF64 => {
                        adjacent_pair_tree(&ordered[start..cursor], updates, action)?
                    }
                    RegretFormat::I32 { .. } | RegretFormat::F32 => {
                        adjacent_pair_sum(&ordered[start..cursor], updates, action)
                    }
                };
            }
        }
        if trace_limit_bytes != 0 {
            let contribution_count = product(cursor - start, width)?;
            let requested = add(
                product(first.key.path.len(), size_of::<crate::Edge>())?,
                add(
                    product(width, size_of::<ActionToken>())?,
                    product(add(width, contribution_count)?, size_of::<u64>())?,
                )?,
            )?;
            let requested = add(requested, usize::from(masks.is_some()) * (cursor - start))?;
            check(
                "numeric trace",
                add(trace_bytes, requested)?,
                trace_limit_bytes,
            )?;
            check("merge", add(scratch, requested)?, store.limits.ledger.merge)?;
            let mut path = Vec::new();
            path.try_reserve_exact(first.key.path.len())
                .map_err(|_| StoreError::Allocation)?;
            path.extend_from_slice(&first.key.path);
            let mut traced_actions = Vec::new();
            traced_actions
                .try_reserve_exact(width)
                .map_err(|_| StoreError::Allocation)?;
            traced_actions.extend_from_slice(actions);
            let mut aggregate_bits = Vec::new();
            aggregate_bits
                .try_reserve_exact(width)
                .map_err(|_| StoreError::Allocation)?;
            aggregate_bits.extend(values[..width].iter().map(|value| value.to_bits()));
            let mut contribution_bits = Vec::new();
            contribution_bits
                .try_reserve_exact(contribution_count)
                .map_err(|_| StoreError::Allocation)?;
            for item in &ordered[start..cursor] {
                contribution_bits.extend(
                    updates[item.visit]
                        .deltas
                        .iter()
                        .map(|value| value.to_bits()),
                );
            }
            let mut contribution_masks = Vec::new();
            if let Some(masks) = masks {
                contribution_masks
                    .try_reserve_exact(cursor - start)
                    .map_err(|_| StoreError::Allocation)?;
                contribution_masks
                    .extend(ordered[start..cursor].iter().map(|item| masks[item.visit]));
            }
            let actual = add(
                product(path.capacity(), size_of::<crate::Edge>())?,
                add(
                    product(traced_actions.capacity(), size_of::<ActionToken>())?,
                    product(
                        add(aggregate_bits.capacity(), contribution_bits.capacity())?,
                        size_of::<u64>(),
                    )?,
                )?,
            )?;
            let actual = add(actual, contribution_masks.capacity())?;
            trace_bytes = add(trace_bytes, actual)?;
            scratch = add(scratch, actual)?;
            check("numeric trace", trace_bytes, trace_limit_bytes)?;
            check("merge", scratch, store.limits.ledger.merge)?;
            trace.push(AggregateTrace {
                key: LogicalKey {
                    path,
                    actor: first.key.actor,
                    street: first.key.street,
                    bucket: first.key.bucket,
                },
                actions: traced_actions,
                aggregate_bits,
                contribution_bits,
                contribution_masks,
                multiplicity: cursor - start,
                generation: generation_after,
                next_pass: expected_pass,
                pass_count,
            });
        }
        let probe = store.index.probe(key, &reserved);
        let hit = matches!(probe.outcome, ProbeOutcome::Hit { .. });
        stats.record(probe.probes, probe.collisions, hit)?;
        let (offset, placement, flat) = match probe.outcome {
            ProbeOutcome::Hit { slot, descriptor } => {
                if absolute {
                    return Err(StoreError::Invalid("import requires fresh rows"));
                }
                let span = store.existing_span(probe.shard, slot, descriptor, actions)?;
                (span.start, None, store.flat_slot(probe.shard, slot))
            }
            ProbeOutcome::Vacant { slot } => {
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
                (offset, Some(placement), store.flat_slot(probe.shard, slot))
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
        match &mut writes {
            PreparedWrites::F64(writes) => {
                if hit {
                    let RegretView::F64(old) = store.payload.view(offset..offset + width) else {
                        unreachable!("prepared format")
                    };
                    let scale = if let Some(epoch) = discount_epoch {
                        let stamp = store.timestamps.as_ref().expect("discount format")[flat];
                        if stamp == 0 || u64::from(stamp) > expected_generation {
                            return Err(StoreError::Invalid("discount row timestamp"));
                        }
                        Some(f64::from(stamp) / f64::from(epoch))
                    } else {
                        None
                    };
                    for (action, (value, old)) in values[..width].iter_mut().zip(old).enumerate() {
                        if evaluated & (1u8 << action) == 0 {
                            *value = *old;
                        } else if let Some(scale) = scale {
                            let prior = scale * *old;
                            *value = prior + *value;
                        } else {
                            *value += *old;
                        }
                        if !value.is_finite() {
                            return Err(StoreError::Numeric("cumulative regret"));
                        }
                    }
                } else if epoch {
                    if omitted.is_some() {
                        return Err(StoreError::Invalid("masked update to unseen row"));
                    }
                    // Preserve the f64 signed-zero behavior of a vacant row.
                    for value in &mut values[..width] {
                        *value += 0.0;
                    }
                }
                if let Some(epoch) = discount_epoch {
                    timestamp_updates.push((flat, epoch));
                }
                writes.push(Write {
                    offset,
                    width,
                    evaluated,
                    values,
                    layout,
                    placement,
                });
            }
            PreparedWrites::F32(writes) => {
                let RegretView::F32(old) = store.payload.view(offset..offset + width) else {
                    unreachable!("prepared format")
                };
                let mut final_values = [0.0f32; MAX_WIDTH];
                let street_stats =
                    &mut f32_epoch.as_mut().expect("f32 format")[usize::from(key.street())];
                for action in 0..width {
                    let prior = if hit { old[action] } else { 0.0 };
                    final_values[action] = if absolute {
                        checked_f32_conversion(
                            values[action],
                            &first.key,
                            actions[action],
                            generation_after,
                        )?
                    } else {
                        let (value, diagnostics) = checked_f32_update(
                            prior,
                            values[action],
                            &first.key,
                            actions[action],
                            generation_after,
                        )?;
                        street_stats.record(diagnostics)?;
                        value
                    };
                }
                writes.push(Write {
                    offset,
                    width,
                    evaluated,
                    values: final_values,
                    layout,
                    placement,
                });
            }
            PreparedWrites::I32(writes) => {
                let RegretView::I32 {
                    units,
                    units_per_chip,
                } = store.payload.view(offset..offset + width)
                else {
                    unreachable!("prepared format")
                };
                let mut final_values = [0; MAX_WIDTH];
                let street_stats =
                    &mut integer_epoch.as_mut().expect("integer format")[usize::from(key.street())];
                street_stats.max_multiplicity = street_stats.max_multiplicity.max(cursor - start);
                for action in 0..width {
                    let prior = if hit { units[action] } else { 0 };
                    let (value, increment) = checked_integer_update(
                        prior,
                        values[action],
                        units_per_chip,
                        &first.key,
                        actions[action],
                        generation_after,
                    )?;
                    final_values[action] = value;
                    street_stats.max_increment_magnitude = street_stats
                        .max_increment_magnitude
                        .max(increment.unsigned_abs());
                }
                writes.push(Write {
                    offset,
                    width,
                    evaluated,
                    values: final_values,
                    layout,
                    placement,
                });
            }
        }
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
        timestamp_updates,
        layout_growth,
        trace,
        integer_epoch,
        f32_epoch,
        next_slot,
        rows_after,
        new_rows,
        stats,
        scratch,
        _reservation: reservation,
    })
}

pub(crate) fn commit(store: &mut ResidentStore, batch: PreparedBatch) -> Result<(), StoreError> {
    commit_traced(store, batch).map(|_| ())
}

pub(crate) fn commit_traced(
    store: &mut ResidentStore,
    batch: PreparedBatch,
) -> Result<Vec<AggregateTrace>, StoreError> {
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
    match batch.writes {
        PreparedWrites::F64(writes) => {
            for write in writes {
                let Payload::F64(payload) = &mut store.payload else {
                    unreachable!("prepared format")
                };
                let target = &mut payload[write.offset..write.offset + write.width];
                if write.evaluated == (1u8 << write.width) - 1 {
                    target.copy_from_slice(&write.values[..write.width]);
                } else {
                    for (action, (value, prepared)) in
                        target.iter_mut().zip(write.values).enumerate()
                    {
                        if write.evaluated & (1u8 << action) != 0 {
                            *value = prepared;
                        }
                    }
                }
                publish_placement(store, write.placement, write.layout);
            }
        }
        PreparedWrites::F32(writes) => {
            for write in writes {
                let Payload::F32(payload) = &mut store.payload else {
                    unreachable!("prepared format")
                };
                payload[write.offset..write.offset + write.width]
                    .copy_from_slice(&write.values[..write.width]);
                publish_placement(store, write.placement, write.layout);
            }
        }
        PreparedWrites::I32(writes) => {
            for write in writes {
                let Payload::I32 { units, .. } = &mut store.payload else {
                    unreachable!("prepared format")
                };
                units[write.offset..write.offset + write.width]
                    .copy_from_slice(&write.values[..write.width]);
                publish_placement(store, write.placement, write.layout);
            }
        }
    }
    if let Some(timestamps) = &mut store.timestamps {
        for (flat, epoch) in batch.timestamp_updates {
            timestamps[flat] = epoch;
        }
    }
    store.used = batch.next_slot;
    store.rows = batch.rows_after;
    store.generation = batch.generation_after;
    store.next_pass = batch.pass_after;
    store.peak_merge = store.peak_merge.max(batch.scratch);
    store.stats.set(stats);
    store.integer_epoch = batch.integer_epoch;
    store.f32_epoch = batch.f32_epoch;
    Ok(batch.trace)
}

fn publish_placement(
    store: &mut ResidentStore,
    placement: Option<Placement>,
    layout: StagedLayout,
) {
    if let Some(placement) = placement {
        let flat = store.flat_slot(placement.shard, placement.slot);
        let desc = Descriptor::decode(placement.entry.descriptor).expect("prepared descriptor");
        store.layouts.publish(flat, desc, layout);
        store.index.publish(placement);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ROOT;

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
