//! Fixed-capacity resident rows. Physical addresses never leave this store.
use std::{
    cell::Cell,
    mem::{align_of, size_of},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use serde::Serialize;

use crate::{
    Edge, F32UpdateDiagnostics, PackedKey, PrefixDictionary, RegretFormat, ShardIndex, StoreError,
    capacity::{Ledger, ResidentLimits, add, check, product},
    layout::{LayoutGrowth, LayoutStorage, StagedLayout},
    prefix::PrefixNode,
    prepare::PreparedBatch,
    shard::{IndexSlot, ProbeOutcome},
};

pub const MAX_WIDTH: usize = 5;
const MAX_OFFSET: u64 = (1u64 << 48) - 1;
static NEXT_STORE_ID: AtomicU64 = AtomicU64::new(1);

/// Namespace has one fixed seat order, current-street recall and key encoding v1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Namespace {
    pub rules: [u8; 32],
    pub menu: [u8; 32],
    pub artifact: [u8; 32],
    pub buckets: [u16; 4],
}

impl Namespace {
    /// Namespace contract is fixed: exact keys v1, canonical seat order and current street recall.
    pub fn digest(self) -> [u8; 32] {
        let mut hash = blake3::Hasher::new();
        hash.update(b"resident-namespace-v1/BTN-SB-BB-UTG-HJ-CO/current-street/packed-key-v1\0");
        for bytes in [&self.rules, &self.menu, &self.artifact] {
            hash.update(bytes);
        }
        for count in self.buckets {
            hash.update(&count.to_le_bytes());
        }
        *hash.finalize().as_bytes()
    }

    fn validate(self) -> Result<(), StoreError> {
        if self.buckets[0] != 169 || self.buckets.iter().any(|count| !(1..=256).contains(count)) {
            return Err(StoreError::Invalid("namespace bucket counts"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
pub struct LogicalKey {
    pub path: Vec<Edge>,
    pub actor: u8,
    pub street: u8,
    pub bucket: u16,
}

/// Exact ordered action representation. Non-raise tags require total=0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, Serialize)]
pub struct ActionToken {
    pub tag: u8,
    pub total: u64,
}

impl ActionToken {
    pub(crate) fn validate(actions: &[Self]) -> Result<(), StoreError> {
        if !(2..=MAX_WIDTH).contains(&actions.len()) {
            return Err(StoreError::Invalid("decision menu width"));
        }
        for (index, action) in actions.iter().enumerate() {
            if action.tag > 3
                || (action.tag == 3) != (action.total != 0)
                || actions[..index].contains(action)
            {
                return Err(StoreError::Invalid("action layout"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Update {
    pub key: LogicalKey,
    pub actions: Vec<ActionToken>,
    pub deltas: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LogicalRow {
    pub key: LogicalKey,
    pub actions: Vec<ActionToken>,
    pub regrets: Vec<f64>,
}

/// Low 48 bits are element offset; next byte is width; high byte flags=v1 zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Descriptor(u64);

impl Descriptor {
    pub fn pack(offset: usize, width: usize) -> Result<Self, StoreError> {
        let offset = u64::try_from(offset).map_err(|_| StoreError::Invalid("descriptor offset"))?;
        if offset > MAX_OFFSET || !(1..=MAX_WIDTH).contains(&width) {
            return Err(StoreError::Invalid("descriptor offset or width"));
        }
        Ok(Self(offset | ((width as u64) << 48)))
    }

    pub fn decode(raw: u64) -> Result<Self, StoreError> {
        let width = ((raw >> 48) & 255) as usize;
        if raw >> 56 != 0
            || !(1..=MAX_WIDTH).contains(&width)
            || usize::try_from(raw & MAX_OFFSET).is_err()
        {
            return Err(StoreError::Invalid("descriptor flags or width"));
        }
        Ok(Self(raw))
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
    pub const fn offset(self) -> usize {
        (self.0 & ((1u64 << 48) - 1)) as usize
    }
    pub const fn width(self) -> usize {
        ((self.0 >> 48) & 255) as usize
    }

    pub fn span(self, initialized: usize) -> Result<std::ops::Range<usize>, StoreError> {
        let start = self.offset();
        let end = start
            .checked_add(self.width())
            .ok_or(StoreError::Numeric("span end"))?;
        if end > initialized {
            return Err(StoreError::Invalid("span exceeds initialized extent"));
        }
        Ok(start..end)
    }
}

const _: () = assert!(size_of::<IndexSlot>() == 16);
const _: () = assert!(align_of::<IndexSlot>() == 8);

#[derive(Clone, Copy, Debug, Default)]
pub struct ProbeStats {
    pub probes: u64,
    pub max_probe: usize,
    /// Bins 0 through 15 count exact lengths; bin 16 counts all longer probes.
    pub probe_histogram: [u64; 17],
    pub collisions: u64,
    pub hits: u64,
    pub misses: u64,
}

impl ProbeStats {
    pub(crate) fn record(
        &mut self,
        probes: usize,
        collisions: usize,
        hit: bool,
    ) -> Result<(), StoreError> {
        self.probes = self
            .probes
            .checked_add(probes as u64)
            .ok_or(StoreError::Numeric("probe stats"))?;
        self.collisions = self
            .collisions
            .checked_add(collisions as u64)
            .ok_or(StoreError::Numeric("collision stats"))?;
        self.max_probe = self.max_probe.max(probes);
        let bin = &mut self.probe_histogram[probes.min(16)];
        *bin = bin
            .checked_add(1)
            .ok_or(StoreError::Numeric("probe histogram"))?;
        let count = if hit {
            &mut self.hits
        } else {
            &mut self.misses
        };
        *count = count
            .checked_add(1)
            .ok_or(StoreError::Numeric("lookup stats"))?;
        Ok(())
    }

    pub fn checked_add(self, other: Self) -> Result<Self, StoreError> {
        let mut probe_histogram = self.probe_histogram;
        for (left, right) in probe_histogram.iter_mut().zip(other.probe_histogram) {
            *left = left
                .checked_add(right)
                .ok_or(StoreError::Numeric("probe histogram"))?;
        }
        Ok(Self {
            max_probe: self.max_probe.max(other.max_probe),
            probe_histogram,
            probes: self
                .probes
                .checked_add(other.probes)
                .ok_or(StoreError::Numeric("probe stats"))?,
            collisions: self
                .collisions
                .checked_add(other.collisions)
                .ok_or(StoreError::Numeric("collision stats"))?,
            hits: self
                .hits
                .checked_add(other.hits)
                .ok_or(StoreError::Numeric("lookup stats"))?,
            misses: self
                .misses
                .checked_add(other.misses)
                .ok_or(StoreError::Numeric("lookup stats"))?,
        })
    }
}

/// Fixed-size exact action metadata per index slot, separately priced in index budget.
pub(crate) type ActionLayout = [ActionToken; MAX_WIDTH];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct IntegerEpochStats {
    pub max_multiplicity: usize,
    pub max_increment_magnitude: u64,
}

/// Signed range observations over all initialized values on a street.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct IntegerRangeDiagnostics {
    pub minimum_units: Option<i32>,
    pub maximum_units: Option<i32>,
    pub negative_headroom: Option<i64>,
    pub positive_headroom: Option<i64>,
    pub values_at_or_above_50_75_90_95: [u64; 4],
}

impl IntegerRangeDiagnostics {
    fn record(&mut self, value: i32) -> Result<(), StoreError> {
        let minimum = self.minimum_units.map_or(value, |old| old.min(value));
        let maximum = self.maximum_units.map_or(value, |old| old.max(value));
        self.minimum_units = Some(minimum);
        self.maximum_units = Some(maximum);
        self.negative_headroom = Some(i64::from(minimum) - i64::from(i32::MIN));
        self.positive_headroom = Some(i64::from(i32::MAX) - i64::from(maximum));
        let range = if value < 0 {
            -i64::from(i32::MIN)
        } else {
            i64::from(i32::MAX)
        };
        let magnitude = i64::from(value).abs();
        for (count, percent) in self
            .values_at_or_above_50_75_90_95
            .iter_mut()
            .zip([50, 75, 90, 95])
        {
            if magnitude * 100 >= range * percent {
                *count = count
                    .checked_add(1)
                    .ok_or(StoreError::Numeric("integer range count"))?;
            }
        }
        Ok(())
    }
}

/// Per-street update classification from the last successful f32 epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct F32EpochStats {
    pub absorbed_updates: u64,
    pub underflow_updates: u64,
    pub subnormal_values: u64,
    pub addition_lost_updates: u64,
    pub absorbed_delta_mass: f64,
    pub addition_lost_delta_mass: f64,
    pub underflow_mass: f64,
}

impl F32EpochStats {
    pub(crate) fn record(&mut self, diagnostics: F32UpdateDiagnostics) -> Result<(), StoreError> {
        fn count(value: &mut u64, event: bool) -> Result<(), StoreError> {
            *value = value
                .checked_add(u64::from(event))
                .ok_or(StoreError::Numeric("f32 diagnostic count"))?;
            Ok(())
        }
        count(&mut self.absorbed_updates, diagnostics.absorbed_mass != 0.0)?;
        count(
            &mut self.addition_lost_updates,
            diagnostics.addition_lost_mass != 0.0,
        )?;
        count(
            &mut self.underflow_updates,
            diagnostics.underflow_mass != 0.0,
        )?;
        count(&mut self.subnormal_values, diagnostics.subnormal)?;
        self.absorbed_delta_mass += diagnostics.absorbed_mass;
        self.addition_lost_delta_mass += diagnostics.addition_lost_mass;
        self.underflow_mass += diagnostics.underflow_mass;
        if !self.absorbed_delta_mass.is_finite()
            || !self.addition_lost_delta_mass.is_finite()
            || !self.underflow_mass.is_finite()
        {
            return Err(StoreError::Numeric("f32 diagnostic mass"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct StreetMeasurement {
    pub rows: u64,
    pub prefixes: u64,
    pub action_widths: [u64; MAX_WIDTH + 1],
}

#[derive(Clone, Debug, Serialize)]
pub struct StoreReport {
    pub generation: u64,
    pub next_pass: u64,
    pub rows: usize,
    pub payload_slots: usize,
    pub prefix_count: usize,
    pub occupancy: Vec<usize>,
    pub slots_per_shard: usize,
    pub warn_shards: Vec<usize>,
    pub probes: u64,
    pub max_probe: usize,
    pub probe_histogram: [u64; 17],
    pub collisions: u64,
    pub hits: u64,
    pub misses: u64,
    pub reserved: Ledger,
    pub allocated: Ledger,
    pub live: Ledger,
    pub peak_merge: usize,
    pub physical_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integer_epoch: Option<[IntegerEpochStats; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f32_epoch: Option<[F32EpochStats; 4]>,
}

/// A borrowed row in its native format. Integer units are decoded only on demand.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RegretView<'a> {
    F64(&'a [f64]),
    DiscountedF64 {
        values: &'a [f64],
        last_epoch: u32,
        epoch: u32,
    },
    F32(&'a [f32]),
    I32 {
        units: &'a [i32],
        units_per_chip: u32,
    },
}

impl<'a> RegretView<'a> {
    pub fn len(self) -> usize {
        match self {
            Self::F64(values) | Self::DiscountedF64 { values, .. } => values.len(),
            Self::F32(values) => values.len(),
            Self::I32 { units, .. } => units.len(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn to_vec(self) -> Vec<f64> {
        match self {
            Self::F64(values) => values.to_vec(),
            Self::DiscountedF64 {
                values,
                last_epoch,
                epoch,
            } => {
                let scale = f64::from(last_epoch) / f64::from(epoch);
                values.iter().map(|value| scale * value).collect()
            }
            Self::F32(values) => values.iter().copied().map(f64::from).collect(),
            Self::I32 {
                units,
                units_per_chip,
            } => units
                .iter()
                .map(|&unit| f64::from(unit) / f64::from(units_per_chip))
                .collect(),
        }
    }

    fn slice(self, span: std::ops::Range<usize>) -> Self {
        match self {
            Self::F64(values) => Self::F64(&values[span]),
            Self::DiscountedF64 {
                values,
                last_epoch,
                epoch,
            } => Self::DiscountedF64 {
                values: &values[span],
                last_epoch,
                epoch,
            },
            Self::F32(values) => Self::F32(&values[span]),
            Self::I32 {
                units,
                units_per_chip,
            } => Self::I32 {
                units: &units[span],
                units_per_chip,
            },
        }
    }

    fn as_f64(self) -> Result<&'a [f64], StoreError> {
        match self {
            Self::F64(values) => Ok(values),
            Self::I32 { .. } => Err(StoreError::Invalid(
                "integer regret row requires typed read",
            )),
            Self::F32(_) => Err(StoreError::Invalid("f32 regret row requires typed read")),
            Self::DiscountedF64 { .. } => Err(StoreError::Invalid(
                "discounted regret row requires typed read",
            )),
        }
    }

    fn decoded<'b>(self, buffer: &'b mut [f64; MAX_WIDTH]) -> &'b [f64]
    where
        'a: 'b,
    {
        match self {
            Self::F64(values) => values,
            Self::DiscountedF64 {
                values,
                last_epoch,
                epoch,
            } => {
                let scale = f64::from(last_epoch) / f64::from(epoch);
                for (value, &stored) in buffer.iter_mut().zip(values) {
                    *value = scale * stored;
                }
                &buffer[..values.len()]
            }
            Self::F32(values) => {
                for (value, &stored) in buffer.iter_mut().zip(values) {
                    *value = f64::from(stored);
                }
                &buffer[..values.len()]
            }
            Self::I32 {
                units,
                units_per_chip,
            } => {
                for (value, &unit) in buffer.iter_mut().zip(units) {
                    *value = f64::from(unit) / f64::from(units_per_chip);
                }
                &buffer[..units.len()]
            }
        }
    }
}

pub(crate) enum Payload {
    F64(Vec<f64>),
    F32(Vec<f32>),
    I32 {
        units: Vec<i32>,
        units_per_chip: u32,
    },
}

impl Payload {
    fn new(format: RegretFormat, slots: usize) -> Result<Self, StoreError> {
        Ok(match format {
            RegretFormat::F64 | RegretFormat::DiscountedF64 => Self::F64(filled(slots, 0.0)?),
            RegretFormat::F32 => Self::F32(filled(slots, 0.0)?),
            RegretFormat::I32 { units_per_chip } => Self::I32 {
                units: filled(slots, 0)?,
                units_per_chip,
            },
        })
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::F64(values) => values.len(),
            Self::F32(values) => values.len(),
            Self::I32 { units, .. } => units.len(),
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        match self {
            Self::F64(values) => values.capacity(),
            Self::F32(values) => values.capacity(),
            Self::I32 { units, .. } => units.capacity(),
        }
    }

    pub(crate) const fn format(&self) -> RegretFormat {
        match self {
            Self::F64(_) => RegretFormat::F64,
            Self::F32(_) => RegretFormat::F32,
            Self::I32 { units_per_chip, .. } => RegretFormat::I32 {
                units_per_chip: *units_per_chip,
            },
        }
    }

    pub(crate) fn view(&self, span: std::ops::Range<usize>) -> RegretView<'_> {
        match self {
            Self::F64(values) => RegretView::F64(&values[span]),
            Self::F32(values) => RegretView::F32(&values[span]),
            Self::I32 {
                units,
                units_per_chip,
            } => RegretView::I32 {
                units: &units[span],
                units_per_chip: *units_per_chip,
            },
        }
    }

    #[cfg(test)]
    fn f64_mut(&mut self) -> &mut [f64] {
        match self {
            Self::F64(values) => values,
            Self::I32 { .. } | Self::F32(_) => panic!("test requires f64"),
        }
    }
}

/// Thread-safe read access to one committed store generation. The view borrows
/// immutable slabs; probe accounting stays with the calling worker.
#[derive(Clone, Copy)]
pub struct FrozenStoreView<'a> {
    buckets: [u16; 4],
    max_depth: usize,
    slots_per_shard: usize,
    prefixes: &'a PrefixDictionary,
    index: &'a ShardIndex,
    layouts: &'a LayoutStorage,
    payload: RegretView<'a>,
    timestamps: Option<&'a [u32]>,
    generation: u64,
}

impl<'a> FrozenStoreView<'a> {
    fn validate_key(&self, key: &LogicalKey) -> Result<(), StoreError> {
        PackedKey::pack(1, key.bucket, key.actor, key.street, self.buckets)?;
        if key.path.len() > self.max_depth {
            return Err(StoreError::Invalid("path depth"));
        }
        let mut street = 0u8;
        for edge in &key.path {
            match *edge {
                Edge::Action(ordinal) if usize::from(ordinal) < MAX_WIDTH => {}
                Edge::Street(next) if next == street + 1 && next < 4 => street = next,
                _ => return Err(StoreError::Invalid("path edge or street sequence")),
            }
        }
        if street != key.street {
            return Err(StoreError::Invalid("path street mismatch"));
        }
        Ok(())
    }

    fn existing_span(
        &self,
        shard: usize,
        slot: usize,
        descriptor: u64,
        actions: &[ActionToken],
    ) -> Result<std::ops::Range<usize>, StoreError> {
        let desc = Descriptor::decode(descriptor)?;
        let flat = shard * self.slots_per_shard + slot;
        if desc.width() != actions.len()
            || self.layouts.read(flat, desc)?[..desc.width()] != *actions
        {
            return Err(StoreError::Invalid("regenerated action layout mismatch"));
        }
        desc.span(self.payload.len())
    }

    fn row_view(
        &self,
        flat: usize,
        span: std::ops::Range<usize>,
    ) -> Result<RegretView<'a>, StoreError> {
        let view = self.payload.slice(span);
        let Some(timestamps) = self.timestamps else {
            return Ok(view);
        };
        let epoch =
            u32::try_from(self.generation).map_err(|_| StoreError::Numeric("discount epoch"))?;
        let last_epoch = timestamps[flat];
        if last_epoch == 0 || last_epoch > epoch {
            return Err(StoreError::Invalid("discount row timestamp"));
        }
        let RegretView::F64(values) = view else {
            unreachable!("discounted f64 payload")
        };
        Ok(RegretView::DiscountedF64 {
            values,
            last_epoch,
            epoch,
        })
    }

    pub fn read(
        &self,
        key: &LogicalKey,
        actions: &[ActionToken],
        stats: &mut ProbeStats,
    ) -> Result<Option<&'a [f64]>, StoreError> {
        self.read_typed(key, actions, stats)?
            .map(RegretView::as_f64)
            .transpose()
    }

    pub fn read_typed(
        &self,
        key: &LogicalKey,
        actions: &[ActionToken],
        stats: &mut ProbeStats,
    ) -> Result<Option<RegretView<'a>>, StoreError> {
        self.validate_key(key)?;
        ActionToken::validate(actions)?;
        let Some(history) = self.prefixes.lookup_path(&key.path)? else {
            stats.record(0, 0, false)?;
            return Ok(None);
        };
        let packed = PackedKey::pack(history, key.bucket, key.actor, key.street, self.buckets)?;
        let probe = self.index.probe(packed, &[]);
        let result = match probe.outcome {
            ProbeOutcome::Hit { slot, descriptor } => Some(self.row_view(
                probe.shard * self.slots_per_shard + slot,
                self.existing_span(probe.shard, slot, descriptor, actions)?,
            )?),
            ProbeOutcome::Vacant { .. } => None,
            ProbeOutcome::Exhausted => {
                return Err(StoreError::Invalid("resident probe cycle exhausted"));
            }
        };
        stats.record(probe.probes, probe.collisions, result.is_some())?;
        Ok(result)
    }
}

const CANONICAL_STACK_BYTES: usize = 8192;

struct CanonicalDirectory {
    offsets: Vec<usize>,
    slots: Vec<u32>,
}

pub struct ResidentStore {
    pub(crate) namespace: Namespace,
    pub(crate) limits: ResidentLimits,
    pub(crate) prefixes: PrefixDictionary,
    pub(crate) index: ShardIndex,
    pub(crate) layouts: LayoutStorage,
    pub(crate) payload: Payload,
    pub(crate) timestamps: Option<Vec<u32>>,
    pub(crate) used: usize,
    pub(crate) rows: usize,
    pub(crate) generation: u64,
    pub(crate) next_pass: u64,
    pub(crate) instance: u64,
    pub(crate) preparation: Arc<AtomicBool>,
    pub(crate) stats: Cell<ProbeStats>,
    pub(crate) peak_merge: usize,
    pub(crate) integer_epoch: Option<[IntegerEpochStats; 4]>,
    pub(crate) f32_epoch: Option<[F32EpochStats; 4]>,
    allocated: Ledger,
}

// The reservation token adds a small shared allocation: two Arc refcounts,
// one flag and conservative padding to a word boundary.
const OTHER_METADATA: usize =
    size_of::<ResidentStore>() - size_of::<PrefixDictionary>() - size_of::<ShardIndex>()
        + 3 * size_of::<usize>();

fn copy_slice<T: Copy>(values: &[T]) -> Result<Vec<T>, StoreError> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(values.len())
        .map_err(|_| StoreError::Allocation)?;
    result.extend_from_slice(values);
    Ok(result)
}

fn filled<T: Copy>(count: usize, value: T) -> Result<Vec<T>, StoreError> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| StoreError::Allocation)?;
    result.resize(count, value);
    Ok(result)
}

impl ResidentLimits {
    /// Charge conservative initial fixed-array geometry before allocating any slab.
    pub fn required_allocations(self) -> Result<Ledger, StoreError> {
        self.required_allocations_for(RegretFormat::F64)
    }

    pub fn required_allocations_for(self, format: RegretFormat) -> Result<Ledger, StoreError> {
        self.validate()?;
        format.validate()?;
        let limits = self;
        let slots = product(limits.shard_count, limits.slots_per_shard)?;
        let payload_bytes = product(limits.payload_slots, format.stride())?;
        let index_bytes = add(
            add(
                add(
                    product(slots, size_of::<IndexSlot>())?,
                    LayoutStorage::initial_bytes(
                        limits.action_layout,
                        slots,
                        limits.payload_slots,
                    )?,
                )?,
                product(limits.shard_count, size_of::<usize>())?,
            )?,
            size_of::<ShardIndex>(),
        )?;
        let index_bytes = if format == RegretFormat::DiscountedF64 {
            add(index_bytes, product(slots, size_of::<u32>())?)?
        } else {
            index_bytes
        };
        let history_bytes = add(
            add(
                product(limits.prefix_nodes, size_of::<PrefixNode>())?,
                product(limits.prefix_slots, size_of::<u64>())?,
            )?,
            size_of::<PrefixDictionary>(),
        )?;
        Ok(Ledger {
            payload: payload_bytes,
            index: index_bytes,
            history: history_bytes,
            other: OTHER_METADATA,
            ..Ledger::default()
        })
    }
}

impl ResidentStore {
    pub fn new(namespace: Namespace, limits: ResidentLimits) -> Result<Self, StoreError> {
        Self::new_with_format(namespace, limits, RegretFormat::F64)
    }

    pub fn new_with_format(
        namespace: Namespace,
        limits: ResidentLimits,
        format: RegretFormat,
    ) -> Result<Self, StoreError> {
        namespace.validate()?;
        limits
            .ledger
            .check(limits.required_allocations_for(format)?)?;
        let slots = product(limits.shard_count, limits.slots_per_shard)?;
        let prefixes = PrefixDictionary::new(
            limits.prefix_nodes,
            limits.prefix_slots,
            limits.max_depth,
            limits.mixer,
        )?;
        let index = ShardIndex::new(limits.shard_count, limits.slots_per_shard, limits.mixer)?;
        let layouts = LayoutStorage::new(limits.action_layout, slots, limits.payload_slots)?;
        let payload = Payload::new(format, limits.payload_slots)?;
        let timestamps = if format == RegretFormat::DiscountedF64 {
            Some(filled(slots, 0u32)?)
        } else {
            None
        };
        let timestamp_bytes = timestamps
            .as_ref()
            .map_or(0, |values| values.capacity() * size_of::<u32>());
        let allocated = Ledger {
            payload: product(payload.capacity(), format.stride())?,
            index: add(
                add(index.allocated_bytes(), layouts.allocated_bytes())?,
                timestamp_bytes,
            )?,
            history: prefixes.allocated_bytes(),
            other: OTHER_METADATA,
            ..Ledger::default()
        };
        limits.ledger.check(allocated)?;
        let instance = NEXT_STORE_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| StoreError::Numeric("store instance id exhausted"))?;
        Ok(Self {
            namespace,
            limits,
            prefixes,
            index,
            layouts,
            payload,
            timestamps,
            used: 0,
            rows: 0,
            generation: 0,
            next_pass: 0,
            instance,
            preparation: Arc::new(AtomicBool::new(false)),
            stats: Cell::new(ProbeStats::default()),
            peak_merge: 0,
            integer_epoch: None,
            f32_epoch: None,
            allocated,
        })
    }

    pub const fn regret_format(&self) -> RegretFormat {
        if self.timestamps.is_some() {
            RegretFormat::DiscountedF64
        } else {
            self.payload.format()
        }
    }

    pub fn timestamp_allocated_bytes(&self) -> usize {
        self.timestamps
            .as_ref()
            .map_or(0, |values| values.capacity() * size_of::<u32>())
    }

    /// Maximum aggregate multiplicity and increment magnitude from the last committed epoch.
    pub const fn integer_epoch_stats(&self) -> Option<[IntegerEpochStats; 4]> {
        self.integer_epoch
    }

    pub const fn f32_epoch_stats(&self) -> Option<[F32EpochStats; 4]> {
        self.f32_epoch
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }
    pub const fn next_pass(&self) -> u64 {
        self.next_pass
    }
    pub const fn row_count(&self) -> usize {
        self.rows
    }

    /// Exact metadata charge for the Other ledger, including ownership state.
    pub const fn other_metadata_bytes() -> usize {
        OTHER_METADATA
    }
    pub const fn namespace(&self) -> Namespace {
        self.namespace
    }
    pub const fn limits(&self) -> ResidentLimits {
        self.limits
    }

    pub(crate) fn layout_at(
        &self,
        flat: usize,
        desc: Descriptor,
    ) -> Result<ActionLayout, StoreError> {
        self.layouts.read(flat, desc)
    }

    pub(crate) fn prepare_layout_growth(
        &self,
        next_slot: usize,
        merge_limit: usize,
    ) -> Result<LayoutGrowth, StoreError> {
        let index_base = self.index.allocated_bytes();
        self.layouts.prepare_growth(
            next_slot,
            self.limits.payload_slots,
            index_base,
            self.allocated.index - index_base,
            self.limits.ledger.index,
            merge_limit,
        )
    }

    pub(crate) fn publish_layout_growth(&mut self, growth: LayoutGrowth) {
        self.allocated.index = self.index.allocated_bytes() + growth.allocated_after;
        self.layouts.publish_growth(growth);
    }

    /// Reconstruction reserves only the actual committed action extent.
    pub(crate) fn restore_layouts(&mut self, extent: usize) -> Result<(), StoreError> {
        let growth = self.prepare_layout_growth(extent, self.limits.ledger.merge)?;
        self.peak_merge = self.peak_merge.max(growth.scratch);
        self.publish_layout_growth(growth);
        Ok(())
    }

    pub(crate) fn restore_layout(
        &mut self,
        flat: usize,
        desc: Descriptor,
        actions: &[ActionToken],
    ) -> Result<(), StoreError> {
        let layout = StagedLayout::new(self.limits.action_layout, actions)?;
        self.layouts.publish(flat, desc, layout);
        Ok(())
    }

    pub(crate) fn flat_slot(&self, shard: usize, slot: usize) -> usize {
        shard * self.limits.slots_per_shard + slot
    }

    pub fn frozen_view(&self) -> FrozenStoreView<'_> {
        FrozenStoreView {
            buckets: self.namespace.buckets,
            max_depth: self.limits.max_depth,
            slots_per_shard: self.limits.slots_per_shard,
            prefixes: &self.prefixes,
            index: &self.index,
            layouts: &self.layouts,
            payload: self.payload.view(0..self.used),
            timestamps: self.timestamps.as_deref(),
            generation: self.generation,
        }
    }

    pub(crate) fn validate_key(&self, key: &LogicalKey) -> Result<(), StoreError> {
        self.frozen_view().validate_key(key)
    }

    pub(crate) fn existing_span(
        &self,
        shard: usize,
        slot: usize,
        descriptor: u64,
        actions: &[ActionToken],
    ) -> Result<std::ops::Range<usize>, StoreError> {
        self.frozen_view()
            .existing_span(shard, slot, descriptor, actions)
    }

    pub fn read(
        &self,
        key: &LogicalKey,
        actions: &[ActionToken],
    ) -> Result<Option<&[f64]>, StoreError> {
        let mut stats = self.stats.get();
        let result = self.frozen_view().read(key, actions, &mut stats)?;
        self.stats.set(stats);
        Ok(result)
    }

    pub fn read_typed(
        &self,
        key: &LogicalKey,
        actions: &[ActionToken],
    ) -> Result<Option<RegretView<'_>>, StoreError> {
        let mut stats = self.stats.get();
        let result = self.frozen_view().read_typed(key, actions, &mut stats)?;
        self.stats.set(stats);
        Ok(result)
    }

    /// Number of initialized regret values, excluding unused reservation.
    pub const fn payload_slots(&self) -> usize {
        self.used
    }

    pub fn prefix_count(&self) -> usize {
        self.prefixes.count()
    }

    pub const fn allocated(&self) -> Ledger {
        self.allocated
    }

    /// Conservative upper bound for the selected canonical traversal.
    pub fn canonical_scratch_bound(&self) -> Result<usize, StoreError> {
        check("merge", CANONICAL_STACK_BYTES, self.limits.ledger.merge)?;
        if std::env::var("RINNEGAN_CANONICAL_ORACLE").as_deref() == Ok("1")
            || u32::try_from(self.index.slots().len().saturating_sub(1)).is_err()
        {
            return Ok(CANONICAL_STACK_BYTES);
        }
        let directory = add(
            product(add(self.prefixes.count(), 1)?, size_of::<usize>())?,
            product(self.rows, size_of::<u32>())?,
        )?;
        let total = add(CANONICAL_STACK_BYTES, directory)?;
        Ok(if total <= self.limits.ledger.merge {
            total
        } else {
            CANONICAL_STACK_BYTES
        })
    }

    /// Visit rows by typed full-path order, then street, actor and bucket.
    /// Enumerate occupied index slots into a temporary prefix directory. Use
    /// exhaustive probing if the directory exceeds the merge scratch budget.
    pub fn visit_canonical<E: From<StoreError>>(
        &self,
        mut visit: impl FnMut(&[Edge], PackedKey, &[ActionToken], &[f64]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.visit_canonical_typed(|path, key, actions, regrets| {
            let mut buffer = [0.0; MAX_WIDTH];
            visit(path, key, actions, regrets.decoded(&mut buffer))
        })
    }

    pub fn visit_canonical_typed<E: From<StoreError>>(
        &self,
        visit: impl FnMut(&[Edge], PackedKey, &[ActionToken], RegretView<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let scratch = self.canonical_scratch_bound()?;
        if self.preparation.load(Ordering::Acquire) {
            return Err(StoreError::Stale.into());
        }
        let directory = if scratch > CANONICAL_STACK_BYTES {
            match self.canonical_directory() {
                Ok(directory) => Some(directory),
                Err(StoreError::Allocation | StoreError::Capacity { .. }) => None,
                Err(error) => return Err(error.into()),
            }
        } else {
            None
        };
        self.visit_canonical_impl(directory.as_ref(), visit)
    }

    /// Comparison oracle using exhaustive actor/bucket probes at each prefix.
    pub fn visit_canonical_oracle<E: From<StoreError>>(
        &self,
        mut visit: impl FnMut(&[Edge], PackedKey, &[ActionToken], &[f64]) -> Result<(), E>,
    ) -> Result<(), E> {
        check("merge", CANONICAL_STACK_BYTES, self.limits.ledger.merge)?;
        if self.preparation.load(Ordering::Acquire) {
            return Err(StoreError::Stale.into());
        }
        self.visit_canonical_impl(None, |path, key, actions, regrets| {
            let mut buffer = [0.0; MAX_WIDTH];
            visit(path, key, actions, regrets.decoded(&mut buffer))
        })
    }

    fn canonical_directory(&self) -> Result<CanonicalDirectory, StoreError> {
        let count = self.prefixes.count();
        let mut offsets = filled(add(count, 1)?, 0usize)?;
        let mut slots = filled(self.rows, 0u32)?;
        let allocated = add(
            CANONICAL_STACK_BYTES,
            add(
                product(offsets.capacity(), size_of::<usize>())?,
                product(slots.capacity(), size_of::<u32>())?,
            )?,
        )?;
        check("merge", allocated, self.limits.ledger.merge)?;

        let index = self.index.slots();
        for entry in index.iter().filter(|entry| entry.key != 0) {
            let key = PackedKey::decode(entry.key, self.namespace.buckets)?;
            let id = usize::try_from(key.history())
                .map_err(|_| StoreError::Invalid("canonical prefix id"))?;
            let group = offsets
                .get_mut(id)
                .ok_or(StoreError::Invalid("canonical prefix id"))?;
            *group = add(*group, 1)?;
        }
        for i in 1..offsets.len() {
            offsets[i] = add(offsets[i - 1], offsets[i])?;
        }
        if offsets[count] != self.rows {
            return Err(StoreError::Invalid("canonical traversal row count"));
        }

        // Reuse each group's start offset as its write cursor. After the scan,
        // shifting the resulting end offsets restores the original starts.
        // Every key in this immutable index was decoded and checked above.
        for (flat, entry) in index.iter().enumerate().filter(|(_, entry)| entry.key != 0) {
            let history = (entry.key & crate::MAX_HISTORY_ID) as usize;
            let cursor = &mut offsets[history - 1];
            slots[*cursor] =
                u32::try_from(flat).map_err(|_| StoreError::Invalid("canonical physical slot"))?;
            *cursor += 1;
        }
        offsets.copy_within(..count, 1);
        offsets[0] = 0;
        for group in offsets.windows(2) {
            slots[group[0]..group[1]].sort_unstable_by_key(|slot| index[*slot as usize].key);
        }
        Ok(CanonicalDirectory { offsets, slots })
    }

    fn visit_canonical_impl<E: From<StoreError>>(
        &self,
        directory: Option<&CanonicalDirectory>,
        mut visit: impl FnMut(&[Edge], PackedKey, &[ActionToken], RegretView<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut path = [Edge::Action(0); 244];
        let mut ids = [1u64; 245];
        let mut streets = [0u8; 245];
        // 0 visits the current node, 1..=5 visits action children,
        // 6 visits the next street child, and 7 ascends.
        let mut cursors = [0u8; 245];
        let mut depth = 0;
        let mut rows = 0usize;
        let mut visited_prefixes = 0usize;
        loop {
            let street = streets[depth];
            let cursor = cursors[depth];
            if cursor == 0 {
                visited_prefixes += 1;
                if let Some(directory) = directory {
                    let id = usize::try_from(ids[depth])
                        .map_err(|_| StoreError::Invalid("canonical prefix id"))?;
                    let group = directory
                        .offsets
                        .get(id - 1..=id)
                        .ok_or(StoreError::Invalid("canonical prefix id"))?;
                    let mut previous = 0;
                    for &slot in &directory.slots[group[0]..group[1]] {
                        let flat = slot as usize;
                        let entry = self.index.slots()[flat];
                        let key = PackedKey::decode(entry.key, self.namespace.buckets)?;
                        if key.history() != ids[depth]
                            || key.street() != street
                            || key.raw() <= previous
                        {
                            return Err(StoreError::Invalid("canonical row key or order").into());
                        }
                        previous = key.raw();
                        let probe = self.index.probe(key, &[]);
                        match probe.outcome {
                            ProbeOutcome::Hit { slot, descriptor }
                                if self.flat_slot(probe.shard, slot) == flat
                                    && descriptor == entry.descriptor => {}
                            _ => {
                                return Err(
                                    StoreError::Invalid("canonical row not reachable").into()
                                );
                            }
                        }
                        self.visit_canonical_row(
                            &path[..depth],
                            key,
                            flat,
                            entry.descriptor,
                            &mut visit,
                        )?;
                        rows += 1;
                    }
                } else {
                    for actor in 0..6 {
                        for bucket in 0..self.namespace.buckets[street as usize] {
                            let key = PackedKey::pack(
                                ids[depth],
                                bucket,
                                actor,
                                street,
                                self.namespace.buckets,
                            )?;
                            let probe = self.index.probe(key, &[]);
                            if let ProbeOutcome::Hit { slot, descriptor } = probe.outcome {
                                self.visit_canonical_row(
                                    &path[..depth],
                                    key,
                                    self.flat_slot(probe.shard, slot),
                                    descriptor,
                                    &mut visit,
                                )?;
                                rows += 1;
                            }
                        }
                    }
                }
                cursors[depth] = 1;
                continue;
            }
            if cursor == 7 || depth == self.limits.max_depth {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                continue;
            }
            cursors[depth] += 1;
            let (edge, child_street) = if cursor <= 5 {
                (Edge::Action(cursor - 1), street)
            } else if street < 3 {
                (Edge::Street(street + 1), street + 1)
            } else {
                continue;
            };
            if let Some(id) = self.prefixes.child(ids[depth], edge) {
                path[depth] = edge;
                depth += 1;
                ids[depth] = id;
                streets[depth] = child_street;
                cursors[depth] = 0;
            }
        }
        if rows != self.rows {
            return Err(StoreError::Invalid("canonical traversal row count").into());
        }
        if visited_prefixes != self.prefixes.count() {
            return Err(StoreError::Invalid("canonical traversal prefix count").into());
        }
        Ok(())
    }

    fn visit_canonical_row<E: From<StoreError>>(
        &self,
        path: &[Edge],
        key: PackedKey,
        flat: usize,
        descriptor: u64,
        visit: &mut impl FnMut(&[Edge], PackedKey, &[ActionToken], RegretView<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let desc = Descriptor::decode(descriptor)?;
        let span = desc.span(self.used)?;
        let layout = self.layout_at(flat, desc)?;
        let actions = &layout[..desc.width()];
        ActionToken::validate(actions)?;
        let regrets = self.frozen_view().row_view(flat, span)?;
        if match regrets {
            RegretView::F64(values) | RegretView::DiscountedF64 { values, .. } => {
                values.iter().any(|value| !value.is_finite())
            }
            RegretView::F32(values) => values.iter().any(|value| !value.is_finite()),
            RegretView::I32 { .. } => false,
        } {
            return Err(StoreError::Numeric("resident regret").into());
        }
        visit(path, key, actions, regrets)
    }

    /// Comparison-only expansion. No expanded map is held by the training store.
    pub fn expand(&self) -> Result<Vec<LogicalRow>, StoreError> {
        let mut result = Vec::new();
        result
            .try_reserve_exact(self.rows)
            .map_err(|_| StoreError::Allocation)?;
        let mut spans = Vec::new();
        spans
            .try_reserve_exact(self.rows)
            .map_err(|_| StoreError::Allocation)?;
        for (flat, entry) in self.index.slots().iter().enumerate() {
            if entry.key == 0 {
                continue;
            }
            let packed = PackedKey::decode(entry.key, self.namespace.buckets)?;
            let desc = Descriptor::decode(entry.descriptor)?;
            let span = desc.span(self.used)?;
            spans.push(span.clone());
            let actions = self.layout_at(flat, desc)?[..desc.width()].to_vec();
            ActionToken::validate(&actions)?;
            let key = LogicalKey {
                path: self.prefixes.expand(packed.history())?,
                actor: packed.actor(),
                street: packed.street(),
                bucket: packed.bucket(),
            };
            self.validate_key(&key)?;
            result.push(LogicalRow {
                key,
                actions,
                regrets: self.frozen_view().row_view(flat, span)?.to_vec(),
            });
        }
        spans.sort_unstable_by_key(|span| span.start);
        let mut cursor = 0;
        for span in spans {
            if span.start != cursor {
                return Err(StoreError::Invalid("overlapping or gapped live spans"));
            }
            cursor = span.end;
        }
        if cursor != self.used || result.len() != self.rows {
            return Err(StoreError::Invalid("resident extent or row count"));
        }
        // Stable full-path ordering by typed ordinal/street edge, street, actor, bucket.
        result.sort_unstable_by(|a, b| {
            a.key
                .path
                .cmp(&b.key.path)
                .then(a.key.street.cmp(&b.key.street))
                .then(a.key.actor.cmp(&b.key.actor))
                .then(a.key.bucket.cmp(&b.key.bucket))
        });
        Ok(result)
    }

    pub fn prepare(
        &self,
        updates: &[Update],
        expected_generation: u64,
        expected_pass: u64,
    ) -> Result<PreparedBatch, StoreError> {
        crate::prepare::prepare(self, updates, expected_generation, expected_pass, false)
    }

    /// Prepare all raw contributions for one frozen epoch. Input order is the
    /// canonical chunk, pass, event order. Include the peak bytes still held
    /// by the caller in the merge category (including the input updates).
    pub fn prepare_epoch(
        &self,
        updates: &[Update],
        expected_generation: u64,
        expected_pass: u64,
        pass_count: u64,
        worker_stats: ProbeStats,
        input_bytes: usize,
    ) -> Result<PreparedBatch, StoreError> {
        crate::prepare::prepare_epoch(
            self,
            updates,
            expected_generation,
            expected_pass,
            pass_count,
            worker_stats,
            input_bytes,
            0,
            None,
        )
    }

    /// Retain the complete reduced epoch only within an explicitly admitted byte bound.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_epoch_traced(
        &self,
        updates: &[Update],
        expected_generation: u64,
        expected_pass: u64,
        pass_count: u64,
        worker_stats: ProbeStats,
        input_bytes: usize,
        trace_limit_bytes: usize,
    ) -> Result<PreparedBatch, StoreError> {
        crate::prepare::prepare_epoch(
            self,
            updates,
            expected_generation,
            expected_pass,
            pass_count,
            worker_stats,
            input_bytes,
            trace_limit_bytes,
            None,
        )
    }

    /// Prepare a selectively traversed epoch. Mask bits refer to absolute
    /// menu ordinals, preserving omitted actions' exact stored bits.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_epoch_masked(
        &self,
        updates: &[Update],
        expected_generation: u64,
        expected_pass: u64,
        pass_count: u64,
        worker_stats: ProbeStats,
        input_bytes: usize,
        trace_limit_bytes: usize,
        masks: &[u8],
    ) -> Result<PreparedBatch, StoreError> {
        crate::prepare::prepare_epoch(
            self,
            updates,
            expected_generation,
            expected_pass,
            pass_count,
            worker_stats,
            input_bytes,
            trace_limit_bytes,
            Some(masks),
        )
    }

    /// Release committed records to the caller. Consume and drop them before the next
    /// preparation, or include their retained bytes in the following input budget.
    pub fn commit_traced(
        &mut self,
        batch: PreparedBatch,
    ) -> Result<Vec<crate::AggregateTrace>, StoreError> {
        crate::prepare::commit_traced(self, batch)
    }

    pub fn commit(&mut self, batch: PreparedBatch) -> Result<(), StoreError> {
        crate::prepare::commit(self, batch)
    }

    /// Import validated logical records into an otherwise-empty store. The import
    /// uses absolute regret bits, including signed zero, rather than delta addition.
    pub fn import(
        namespace: Namespace,
        limits: ResidentLimits,
        rows: &[LogicalRow],
        generation: u64,
        next_pass: u64,
    ) -> Result<Self, StoreError> {
        let mut store = Self::new(namespace, limits)?;
        let mut scratch = product(rows.len(), size_of::<Update>())?;
        for row in rows {
            scratch = add(scratch, product(row.key.path.len(), size_of::<Edge>())?)?;
            scratch = add(
                scratch,
                product(row.actions.len(), size_of::<ActionToken>())?,
            )?;
            scratch = add(scratch, product(row.regrets.len(), size_of::<f64>())?)?;
        }
        check("merge", scratch, limits.ledger.merge)?;
        let mut updates = Vec::new();
        updates
            .try_reserve_exact(rows.len())
            .map_err(|_| StoreError::Allocation)?;
        scratch = product(updates.capacity(), size_of::<Update>())?;
        check("merge", scratch, limits.ledger.merge)?;
        for row in rows {
            let path = copy_slice(&row.key.path)?;
            let actions = copy_slice(&row.actions)?;
            let deltas = copy_slice(&row.regrets)?;
            scratch = add(scratch, product(path.capacity(), size_of::<Edge>())?)?;
            scratch = add(
                scratch,
                product(actions.capacity(), size_of::<ActionToken>())?,
            )?;
            scratch = add(scratch, product(deltas.capacity(), size_of::<f64>())?)?;
            check("merge", scratch, limits.ledger.merge)?;
            updates.push(Update {
                key: LogicalKey {
                    path,
                    actor: row.key.actor,
                    street: row.key.street,
                    bucket: row.key.bucket,
                },
                actions,
                deltas,
            });
        }
        // Keep duplicate records and transient import updates within the merge budget.
        store.limits.ledger.merge = limits.ledger.merge - scratch;
        let batch = crate::prepare::prepare(&store, &updates, 0, 0, true)?;
        crate::prepare::commit(&mut store, batch)?;
        store.peak_merge = add(store.peak_merge, scratch)?;
        store.limits = limits;
        store.generation = generation;
        store.next_pass = next_pass;
        Ok(store)
    }

    /// Canonical physical-state digest independent of probe accounting.
    pub fn physical_digest(&self) -> String {
        let mut hash = blake3::Hasher::new();
        match self.regret_format() {
            RegretFormat::F64 => {
                hash.update(b"resident-store-physical-v1\0");
            }
            RegretFormat::DiscountedF64 => {
                hash.update(b"resident-store-physical-r2-v1\0");
            }
            RegretFormat::F32 => {
                hash.update(b"resident-store-physical-f32-v1\0");
            }
            RegretFormat::I32 { units_per_chip } => {
                hash.update(b"resident-store-physical-i32-v1\0");
                hash.update(&units_per_chip.to_le_bytes());
            }
        }
        for value in [
            self.generation,
            self.next_pass,
            self.rows as u64,
            self.used as u64,
        ] {
            hash.update(&value.to_le_bytes());
        }
        hash.update(&self.namespace.digest());
        hash.update(&self.prefixes.digest());
        for capacity in [
            self.payload.len(),
            self.limits.shard_count,
            self.limits.slots_per_shard,
        ] {
            hash.update(&(capacity as u64).to_le_bytes());
        }
        for occupancy in self.index.occupancy() {
            hash.update(&(*occupancy as u64).to_le_bytes());
        }
        const RECORD_BYTES: usize = 16 + MAX_WIDTH * 9;
        let mut zero_slots = 0;
        for (flat, entry) in self.index.slots().iter().enumerate() {
            if entry.key == 0 && entry.descriptor == 0 && self.layouts.vacant_is_zero(flat) {
                zero_slots += 1;
                continue;
            }
            crate::digest_bytes::zeros(&mut hash, zero_slots, RECORD_BYTES);
            zero_slots = 0;
            let layout = self
                .layouts
                .digest_layout(flat, entry.key, entry.descriptor);
            let mut record = [0; RECORD_BYTES];
            record[..8].copy_from_slice(&entry.key.to_le_bytes());
            record[8..16].copy_from_slice(&entry.descriptor.to_le_bytes());
            for (record, token) in record[16..].as_chunks_mut::<9>().0.iter_mut().zip(layout) {
                record[0] = token.tag;
                record[1..].copy_from_slice(&token.total.to_le_bytes());
            }
            hash.update(&record);
        }
        crate::digest_bytes::zeros(&mut hash, zero_slots, RECORD_BYTES);
        if let Some(timestamps) = &self.timestamps {
            crate::digest_bytes::unsigned_words(&mut hash, timestamps);
        }
        match self.payload.view(0..self.used) {
            RegretView::F64(regrets)
            | RegretView::DiscountedF64 {
                values: regrets, ..
            } => {
                crate::digest_bytes::words(&mut hash, regrets.iter().map(|regret| regret.to_bits()))
            }
            RegretView::F32(regrets) => crate::digest_bytes::f32_words(&mut hash, regrets),
            RegretView::I32 { units, .. } => crate::digest_bytes::signed_words(&mut hash, units),
        }
        hash.finalize().to_hex().to_string()
    }

    /// Count all occupied rows and prefix nodes by street at a durable boundary.
    /// A width histogram uses indices 0 through MAX_WIDTH; width 0 is unused.
    /// Prefix street is the most recent street edge in its root-to-node path.
    /// The scan uses fixed counters and bounded parent walks, independent of store size.
    pub fn street_measurements(&self) -> Result<[StreetMeasurement; 4], StoreError> {
        let mut streets = [StreetMeasurement::default(); 4];
        for entry in self.index.slots().iter().filter(|entry| entry.key != 0) {
            let key = PackedKey::decode(entry.key, self.namespace.buckets)?;
            let width = Descriptor::decode(entry.descriptor)?.width();
            let street = &mut streets[usize::from(key.street())];
            street.rows += 1;
            street.action_widths[width] += 1;
        }
        let nodes = self.prefixes.nodes();
        for index in 0..nodes.len() {
            let mut current = index;
            let street = loop {
                let ancestor = nodes[current];
                match ancestor.edge {
                    Edge::Street(street) => break street,
                    Edge::Action(_) => {
                        let parent = usize::try_from(
                            ancestor
                                .parent
                                .checked_sub(1)
                                .ok_or(StoreError::Invalid("missing prefix parent"))?,
                        )
                        .map_err(|_| StoreError::Invalid("missing prefix parent"))?;
                        if parent >= current {
                            return Err(StoreError::Invalid("invalid prefix parent"));
                        }
                        current = parent;
                    }
                }
            };
            streets
                .get_mut(usize::from(street))
                .ok_or(StoreError::Invalid("invalid prefix street"))?
                .prefixes += 1;
        }
        Ok(streets)
    }

    /// Full live range scan, explicitly separate from the constant-size epoch receipt.
    pub fn integer_range_diagnostics(
        &self,
    ) -> Result<Option<[IntegerRangeDiagnostics; 4]>, StoreError> {
        if !matches!(self.regret_format(), RegretFormat::I32 { .. }) {
            return Ok(None);
        }
        let mut streets = [IntegerRangeDiagnostics::default(); 4];
        for entry in self.index.slots().iter().filter(|entry| entry.key != 0) {
            let key = PackedKey::decode(entry.key, self.namespace.buckets)?;
            let span = Descriptor::decode(entry.descriptor)?.span(self.used)?;
            let RegretView::I32 { units, .. } = self.payload.view(span) else {
                unreachable!("integer format")
            };
            for &unit in units {
                streets[usize::from(key.street())].record(unit)?;
            }
        }
        Ok(Some(streets))
    }

    pub fn report(&self) -> StoreReport {
        let mut report = self.report_light();
        report.physical_digest = self.physical_digest();
        report
    }

    /// Constant-size counters and per-shard occupancy; no physical state scan.
    pub fn report_light(&self) -> StoreReport {
        let stats = self.stats.get();
        let occupancy = self.index.occupancy().to_vec();
        let warn_shards = occupancy
            .iter()
            .enumerate()
            .filter_map(|(id, count)| {
                ((*count as u128) * 10 >= (self.limits.slots_per_shard as u128) * 7).then_some(id)
            })
            .collect();
        StoreReport {
            generation: self.generation,
            next_pass: self.next_pass,
            rows: self.rows,
            payload_slots: self.used,
            prefix_count: self.prefixes.count(),
            occupancy,
            slots_per_shard: self.limits.slots_per_shard,
            warn_shards,
            probes: stats.probes,
            max_probe: stats.max_probe,
            probe_histogram: stats.probe_histogram,
            collisions: stats.collisions,
            hits: stats.hits,
            misses: stats.misses,
            reserved: self.limits.ledger,
            allocated: self.allocated,
            live: Ledger {
                payload: self.used * self.regret_format().stride(),
                index: size_of::<ShardIndex>()
                    + self.limits.shard_count * size_of::<usize>()
                    + self.rows * size_of::<IndexSlot>()
                    + self.layouts.live_bytes(self.rows, self.used)
                    + usize::from(self.timestamps.is_some()) * self.rows * size_of::<u32>(),
                history: size_of::<PrefixDictionary>()
                    + self.prefixes.count() * size_of::<PrefixNode>()
                    + (self.prefixes.count() - 1) * size_of::<u64>(),
                merge: 0,
                other: OTHER_METADATA,
                ..Ledger::default()
            },
            peak_merge: self.peak_merge,
            physical_digest: String::new(),
            integer_epoch: self.integer_epoch,
            f32_epoch: self.f32_epoch,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn namespace() -> Namespace {
        Namespace {
            rules: [1; 32],
            menu: [2; 32],
            artifact: [3; 32],
            buckets: [169, 4, 4, 4],
        }
    }
    fn key(bucket: u16) -> LogicalKey {
        LogicalKey {
            path: vec![],
            actor: 3,
            street: 0,
            bucket,
        }
    }
    fn actions() -> Vec<ActionToken> {
        vec![
            ActionToken { tag: 0, total: 0 },
            ActionToken { tag: 2, total: 0 },
        ]
    }
    fn update(bucket: u16, delta: f64) -> Update {
        Update {
            key: key(bucket),
            actions: actions(),
            deltas: vec![delta; 2],
        }
    }
    fn apply(store: &mut ResidentStore, changes: &[Update]) {
        let plan = store
            .prepare(changes, store.generation(), store.next_pass())
            .unwrap();
        store.commit(plan).unwrap();
    }
    fn new() -> ResidentStore {
        ResidentStore::new(namespace(), ResidentLimits::default()).unwrap()
    }

    fn scalar_physical_digest(store: &ResidentStore) -> String {
        let prefix = &store.prefixes;
        let mut prefix_hash = blake3::Hasher::new();
        prefix_hash.update(b"rinnegan-prefix-v1");
        for value in [
            prefix.max_nodes(),
            prefix.max_depth(),
            prefix.slot_count(),
            prefix.count(),
        ] {
            prefix_hash.update(&(value as u64).to_le_bytes());
        }
        prefix_hash.update(&[store.limits.mixer.tag()]);
        for node in prefix.nodes() {
            prefix_hash.update(&node.parent.to_le_bytes());
            prefix_hash.update(&node.edge.to_bytes());
        }
        for slot in prefix.slots() {
            prefix_hash.update(&slot.to_le_bytes());
        }
        let expected_prefix = *prefix_hash.finalize().as_bytes();
        assert_eq!(prefix.digest(), expected_prefix);

        let mut hash = blake3::Hasher::new();
        hash.update(b"resident-store-physical-v1\0");
        for value in [
            store.generation,
            store.next_pass,
            store.rows as u64,
            store.used as u64,
        ] {
            hash.update(&value.to_le_bytes());
        }
        hash.update(&store.namespace.digest());
        hash.update(&expected_prefix);
        for capacity in [
            store.payload.len(),
            store.limits.shard_count,
            store.limits.slots_per_shard,
        ] {
            hash.update(&(capacity as u64).to_le_bytes());
        }
        for occupancy in store.index.occupancy() {
            hash.update(&(*occupancy as u64).to_le_bytes());
        }
        for (flat, entry) in store.index.slots().iter().enumerate() {
            let layout = store
                .layouts
                .digest_layout(flat, entry.key, entry.descriptor);
            hash.update(&entry.key.to_le_bytes());
            hash.update(&entry.descriptor.to_le_bytes());
            for token in layout {
                hash.update(&[token.tag]);
                hash.update(&token.total.to_le_bytes());
            }
        }
        for regret in store.payload.view(0..store.used).as_f64().unwrap() {
            hash.update(&regret.to_bits().to_le_bytes());
        }
        hash.finalize().to_hex().to_string()
    }

    type CanonicalRow = (Vec<Edge>, u64, Vec<ActionToken>, Vec<u64>);

    fn canonical_rows(
        store: &ResidentStore,
        directory: Option<&CanonicalDirectory>,
    ) -> Result<Vec<CanonicalRow>, StoreError> {
        let mut rows = Vec::new();
        store.visit_canonical_impl(directory, |path, key, actions, regrets| {
            rows.push((
                path.to_vec(),
                key.raw(),
                actions.to_vec(),
                regrets
                    .as_f64()?
                    .iter()
                    .map(|value| value.to_bits())
                    .collect(),
            ));
            Ok(())
        })?;
        Ok(rows)
    }

    #[test]
    fn canonical_scan_parity() {
        for kind in [
            crate::ActionLayoutKind::Wide,
            crate::ActionLayoutKind::Compact,
            crate::ActionLayoutKind::Occupied,
        ] {
            for mixer in [crate::Mixer::Stable, crate::Mixer::Constant] {
                let limits = ResidentLimits {
                    action_layout: kind,
                    mixer,
                    slots_per_shard: 512,
                    ..ResidentLimits::default()
                };
                let mut store = ResidentStore::new(namespace(), limits).unwrap();
                let empty = store.canonical_directory().unwrap();
                assert_eq!(
                    canonical_rows(&store, Some(&empty)).unwrap(),
                    canonical_rows(&store, None).unwrap()
                );
                let mut changes = Vec::new();
                for actor in (0..6).rev() {
                    for bucket in (0..25).rev() {
                        let mut change = update(bucket, f64::from(bucket) * -0.5);
                        change.key.actor = actor;
                        changes.push(change);
                    }
                }
                for actor in 0..6 {
                    for bucket in 0..4 {
                        let mut change = update(bucket, f64::from(bucket));
                        change.key.path = vec![Edge::Action(3), Edge::Street(1), Edge::Action(0)];
                        change.key.actor = actor;
                        change.key.street = 1;
                        changes.push(change);
                    }
                }
                let mut deep = update(5, 1.0);
                deep.key.path = vec![Edge::Action(4); limits.max_depth];
                changes.push(deep);
                for batch in changes.chunks(32) {
                    apply(&mut store, batch);
                }
                store.payload.f64_mut()[0] = -0.0;
                let directory = store.canonical_directory().unwrap();
                let reference = canonical_rows(&store, None).unwrap();
                assert_eq!(canonical_rows(&store, Some(&directory)).unwrap(), reference);
                assert_eq!(reference.len(), changes.len());

                // Restrict scratch after construction to exercise the public fallback.
                drop(directory);
                store.limits.ledger.merge = CANONICAL_STACK_BYTES;
                assert_eq!(
                    store.canonical_scratch_bound().unwrap(),
                    CANONICAL_STACK_BYTES
                );
                let mut fallback = Vec::new();
                store
                    .visit_canonical::<StoreError>(|path, key, actions, regrets| {
                        fallback.push((
                            path.to_vec(),
                            key.raw(),
                            actions.to_vec(),
                            regrets
                                .iter()
                                .map(|regret| regret.to_bits())
                                .collect::<Vec<_>>(),
                        ));
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(fallback, reference);
            }
        }
    }

    #[test]
    fn canonical_scan_rejects_malformed_rows() {
        let mut store = new();
        apply(&mut store, &[update(1, 1.0)]);
        let flat = store
            .index
            .slots()
            .iter()
            .position(|row| row.key != 0)
            .unwrap();
        let original = store.index.slots()[flat];
        let position = |flat: usize, entry| crate::shard::Placement {
            shard: flat / 256,
            slot: flat % 256,
            entry,
        };

        // Invalid actor, bucket, history, street and reserved bits.
        for key in [
            original.key | (4 << 56),
            original.key | (255 << 48),
            (original.key & !crate::MAX_HISTORY_ID) | 2,
            original.key | (1 << 59),
            original.key | (1 << 63),
        ] {
            store
                .index
                .publish(position(flat, IndexSlot { key, ..original }));
            let result = store
                .canonical_directory()
                .and_then(|directory| canonical_rows(&store, Some(&directory)).map(|_| ()));
            assert!(result.is_err());
            assert!(canonical_rows(&store, None).is_err());
        }
        store.index.publish(position(flat, original));

        // Descriptor and payload checks must remain common to both paths.
        store.index.publish(position(
            flat,
            IndexSlot {
                descriptor: original.descriptor | (1 << 63),
                ..original
            },
        ));
        let directory = store.canonical_directory().unwrap();
        assert!(canonical_rows(&store, Some(&directory)).is_err());
        assert!(canonical_rows(&store, None).is_err());
        store.index.publish(position(flat, original));
        store.payload.f64_mut()[0] = f64::NAN;
        assert!(canonical_rows(&store, Some(&directory)).is_err());
        assert!(canonical_rows(&store, None).is_err());
        store.payload.f64_mut()[0] = 1.0;

        // A physically misplaced or duplicate slot is never accepted just
        // because its packed key and descriptor look valid.
        let vacant = store
            .index
            .slots()
            .iter()
            .position(|row| row.key == 0)
            .unwrap();
        store.index.publish(position(vacant, original));
        assert!(store.canonical_directory().is_err());
        store.rows += 1;
        let duplicated = store.canonical_directory().unwrap();
        assert!(canonical_rows(&store, Some(&duplicated)).is_err());
        assert!(canonical_rows(&store, None).is_err());
    }

    #[test]
    fn buffered_physical_digest_matches_original_fields() {
        use crate::ActionLayoutKind;
        for kind in [
            ActionLayoutKind::Wide,
            ActionLayoutKind::Compact,
            ActionLayoutKind::Occupied,
        ] {
            let limits = ResidentLimits {
                slots_per_shard: 4096,
                prefix_slots: 16_384,
                action_layout: kind,
                ..ResidentLimits::default()
            };
            let mut store = ResidentStore::new(namespace(), limits).unwrap();
            assert_eq!(store.physical_digest(), scalar_physical_digest(&store));
            let changes: Vec<_> = (0..600)
                .map(|id| {
                    let mut change = update(id % 169, f64::from(id) * 0.125);
                    change.key.actor = (id / 169) as u8;
                    change.key.path.push(Edge::Action((id % 5) as u8));
                    change
                })
                .collect();
            for batch in changes.chunks(64) {
                apply(&mut store, batch);
            }
            // Exercise exact f64 bits including a nonfinite corrupted value.
            store.payload.f64_mut()[0] = -0.0;
            store.payload.f64_mut()[1] = f64::from_bits(0x7ff8_0000_0000_0001);
            assert_eq!(store.physical_digest(), scalar_physical_digest(&store));
            let flat = store
                .index
                .slots()
                .iter()
                .position(|entry| entry.key == 0)
                .unwrap();
            // The vacant fast path must not silently erase corrupted fields.
            match &mut store.layouts {
                LayoutStorage::Wide(v) => v[flat][0] = ActionToken { tag: 3, total: 999 },
                LayoutStorage::Compact(v) => v[flat][0] = 1001,
                LayoutStorage::Occupied(_) => {}
            }
            assert_eq!(store.physical_digest(), scalar_physical_digest(&store));
            store.index.publish(crate::shard::Placement {
                shard: flat / limits.slots_per_shard,
                slot: flat % limits.slots_per_shard,
                entry: IndexSlot {
                    key: 0,
                    descriptor: 7,
                },
            });
            assert_eq!(store.physical_digest(), scalar_physical_digest(&store));
        }
    }

    #[test]
    fn frozen_reads_publish_probe_stats_only_with_epoch_commit() {
        let mut store = new();
        apply(&mut store, &[update(1, 5.0)]);
        let before = store.report();
        let frozen = store.frozen_view();
        let stats = std::thread::scope(|scope| {
            let existing = scope.spawn(|| {
                let mut stats = ProbeStats::default();
                assert_eq!(
                    frozen.read(&key(1), &actions(), &mut stats).unwrap(),
                    Some(&[5.0, 5.0][..])
                );
                stats
            });
            let absent = scope.spawn(|| {
                let mut stats = ProbeStats::default();
                assert_eq!(frozen.read(&key(2), &actions(), &mut stats).unwrap(), None);
                stats
            });
            existing
                .join()
                .unwrap()
                .checked_add(absent.join().unwrap())
                .unwrap()
        });
        assert_eq!(store.report().probe_histogram, before.probe_histogram);
        let updates = [
            update(1, 1e16),
            update(1, 1.0),
            update(1, -1e16),
            update(1, 1.0),
            update(1, 1.0),
            update(2, 2.0),
        ];
        let batch = store.prepare_epoch(&updates, 1, 1, 96, stats, 0).unwrap();
        assert_eq!(store.physical_digest(), before.physical_digest);
        assert_eq!(store.report().probe_histogram, before.probe_histogram);
        assert_eq!((batch.rows_after(), batch.slots_after()), (2, 4));
        store.commit(batch).unwrap();
        let after = store.report();
        assert_eq!((after.generation, after.next_pass), (2, 97));
        assert_eq!(
            (after.hits - before.hits, after.misses - before.misses),
            (2, 2)
        );
        assert_eq!(
            store.read(&key(1), &actions()).unwrap(),
            Some(&[6.0, 6.0][..])
        );
        assert_eq!(
            store.read(&key(2), &actions()).unwrap(),
            Some(&[2.0, 2.0][..])
        );
    }

    #[test]
    fn epoch_preflight_refusals_preserve_committed_state_and_probes() {
        let limits = ResidentLimits {
            payload_slots: 2,
            ..ResidentLimits::default()
        };
        let mut store = ResidentStore::new(namespace(), limits).unwrap();
        apply(&mut store, &[update(1, 1.0)]);
        let before = store.report();
        let stats = ProbeStats {
            hits: 17,
            ..ProbeStats::default()
        };
        assert!(matches!(
            store.prepare_epoch(&[update(1, 1.0)], 0, 1, 96, stats, 0),
            Err(StoreError::Stale)
        ));
        assert!(matches!(
            store.prepare_epoch(&[update(1, 2.0), update(2, 2.0)], 1, 1, 96, stats, 0),
            Err(StoreError::Capacity {
                component: "payload",
                ..
            })
        ));
        assert!(matches!(
            store.prepare_epoch(
                &[update(1, f64::MAX), update(1, f64::MAX)],
                1,
                1,
                96,
                stats,
                0
            ),
            Err(StoreError::Numeric(_))
        ));
        assert!(matches!(
            store.prepare_epoch(&[update(1, 1.0)], 1, 1, 96, stats, limits.ledger.merge),
            Err(StoreError::Capacity {
                component: "merge",
                ..
            })
        ));
        let after = store.report();
        assert_eq!(before.physical_digest, after.physical_digest);
        assert_eq!(before.probe_histogram, after.probe_histogram);
        assert_eq!(before.hits, after.hits);
        assert_eq!(before.peak_merge, after.peak_merge);
        let batch = store
            .prepare_epoch(&[update(1, 1.0)], 1, 1, 96, stats, 0)
            .unwrap();
        store.commit(batch).unwrap();
        assert_eq!(store.next_pass(), 97);
    }

    #[test]
    fn stale_and_foreign_preparations_are_refused() {
        let mut a = new();
        let mut b = new();
        let plan = a.prepare(&[update(1, 1.0)], 0, 0).unwrap();
        let foreign = b.prepare(&[update(3, 3.0)], 0, 0).unwrap();
        let initial = b.physical_digest();
        assert_eq!(b.commit(plan), Err(StoreError::Stale));
        assert_eq!(initial, b.physical_digest());
        let stale = a.prepare(&[update(2, 2.0)], 0, 0).unwrap();
        // Simulate a changed generation without exposing a mutable production API.
        a.generation = 1;
        let first = a.physical_digest();
        assert_eq!(a.commit(stale), Err(StoreError::Stale));
        assert_eq!(a.commit(foreign), Err(StoreError::Stale));
        assert_eq!(first, a.physical_digest());
        // Both failure paths dropped and released their respective reservations.
        apply(&mut a, &[update(4, 4.0)]);
        apply(&mut b, &[update(3, 3.0)]);
    }

    #[test]
    fn single_preparation_reservation_releases_on_drop_and_failure() {
        let mut store = new();
        let before = store.physical_digest();
        let first = store.prepare(&[update(1, 1.0)], 0, 0).unwrap();
        assert!(matches!(
            store.prepare(&[update(2, 2.0)], 0, 0),
            Err(StoreError::Invalid(
                "resident preparation already outstanding"
            ))
        ));
        assert_eq!(store.physical_digest(), before);
        drop(first);
        // Failed preparation itself also releases the reservation.
        assert!(matches!(
            store.prepare(&[update(2, f64::NAN)], 0, 0),
            Err(StoreError::Numeric(_))
        ));
        assert_eq!(store.physical_digest(), before);
        apply(&mut store, &[update(2, 2.0)]);
        // Success consumes the reservation; subsequent generation can prepare.
        apply(&mut store, &[update(2, 3.0)]);
        assert_eq!(
            store.read(&key(2), &actions()).unwrap(),
            Some(&[5.0, 5.0][..])
        );
        assert_eq!(store.next_pass(), 2);
    }

    #[test]
    fn prefix_and_merge_refusals_do_not_publish() {
        let limits = ResidentLimits {
            prefix_nodes: 1,
            ..ResidentLimits::default()
        };
        let mut store = ResidentStore::new(namespace(), limits).unwrap();
        apply(&mut store, &[update(1, 1.0)]);
        let before = store.report();
        let mut child = update(2, 2.0);
        child.key.path.push(Edge::Action(0));
        child.key.actor = 4;
        assert!(matches!(
            store.prepare(&[update(1, 3.0), child], 1, 1),
            Err(StoreError::Capacity { .. })
        ));
        let after = store.report();
        assert_eq!(before.physical_digest, after.physical_digest);
        assert_eq!(before.probe_histogram, after.probe_histogram);
        let mut ledger = Ledger::micro();
        ledger.merge = 1;
        let store = ResidentStore::new(
            namespace(),
            ResidentLimits {
                ledger,
                ..ResidentLimits::default()
            },
        )
        .unwrap();
        let before = store.physical_digest();
        assert!(matches!(
            store.prepare(&[update(1, 1.0)], 0, 0),
            Err(StoreError::Capacity {
                component: "merge",
                ..
            })
        ));
        assert_eq!(before, store.physical_digest());
    }

    #[test]
    fn numeric_and_exact_action_layout_faults_are_atomic() {
        let mut store = new();
        apply(&mut store, &[update(1, f64::MAX)]);
        let before = store.physical_digest();
        assert!(matches!(
            store.prepare(&[update(1, f64::MAX)], 1, 1),
            Err(StoreError::Numeric(_))
        ));
        let mut mismatch = update(1, 1.0);
        mismatch.actions[1] = ActionToken { tag: 3, total: 250 };
        assert!(matches!(
            store.prepare(&[mismatch.clone()], 1, 1),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.read(&mismatch.key, &mismatch.actions),
            Err(StoreError::Invalid(_))
        ));
        assert_eq!(before, store.physical_digest());
    }

    #[test]
    fn descriptor_fields_and_overlapping_live_spans_are_checked() {
        assert_eq!(Descriptor::pack(4, 2).unwrap().span(6).unwrap(), 4..6);
        assert!(Descriptor::pack(4, 2).unwrap().span(5).is_err());
        assert!(Descriptor::pack(0, 0).is_err());
        assert!(Descriptor::decode(1u64 << 56).is_err());
        let mut store = new();
        apply(&mut store, &[update(1, 1.0), update(2, 2.0)]);
        let packed = PackedKey::pack(1, 2, 3, 0, [169, 4, 4, 4]).unwrap();
        let probe = store.index.probe(packed, &[]);
        let ProbeOutcome::Hit { slot, .. } = probe.outcome else {
            panic!("missing row")
        };
        store.index.publish(crate::shard::Placement {
            shard: probe.shard,
            slot,
            entry: IndexSlot {
                key: packed.raw(),
                descriptor: Descriptor::pack(0, 2).unwrap().raw(),
            },
        });
        assert!(matches!(
            store.expand(),
            Err(StoreError::Invalid("overlapping or gapped live spans"))
        ));
    }

    #[test]
    fn import_keeps_signed_zero_and_deltas_merge_before_prior() {
        let rows = [LogicalRow {
            key: key(1),
            actions: actions(),
            regrets: vec![-0.0, 1.0e16],
        }];
        let mut store =
            ResidentStore::import(namespace(), ResidentLimits::default(), &rows, 48, 48).unwrap();
        let observed = store.read(&key(1), &actions()).unwrap().unwrap();
        assert_eq!(observed[0].to_bits(), (-0.0f64).to_bits());
        let mut a = update(1, 0.0);
        a.deltas[1] = -1e16;
        let mut b = update(1, 0.0);
        b.deltas[1] = 1.0;
        apply(&mut store, &[a, b]);
        let observed = store.read(&key(1), &actions()).unwrap().unwrap();
        assert_eq!(observed[1], 0.0); // (0 + (-1e16) + 1) + 1e16 = 0, not 1.
        assert_eq!(store.next_pass(), 49);
    }

    #[test]
    fn category_limits_are_independent() {
        let mut ledger = Ledger::micro();
        ledger.payload = 8;
        ledger.index = 1;
        ledger.history = 1;
        let mut limits = ResidentLimits {
            ledger,
            ..ResidentLimits::default()
        };
        assert!(matches!(
            ResidentStore::new(namespace(), limits),
            Err(StoreError::Capacity {
                component: "payload",
                ..
            })
        ));
        limits.ledger.payload = Ledger::micro().payload;
        assert!(matches!(
            ResidentStore::new(namespace(), limits),
            Err(StoreError::Capacity {
                component: "index",
                ..
            })
        ));
        limits.ledger.index = Ledger::micro().index;
        assert!(matches!(
            ResidentStore::new(namespace(), limits),
            Err(StoreError::Capacity {
                component: "history",
                ..
            })
        ));
    }
}
