//! Independent, checked blueprint format and indexed immutable reader.
use std::{
    fs::File,
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom},
    mem::size_of,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};

use rinnegan_abstraction::{MAX_MENU_WIDTH, MenuId};
use rinnegan_cards::Card;
use rinnegan_game::{Action, PublicEvent, Street};
use rinnegan_store::RegretFormat;
use rinnegan_store::policy::{
    DecisionKey, PathEdge, PolicyDecodeError, SourceMetadata, normalize_probabilities,
    read_actions, read_key, reference_rules, validate_key_and_actions, validate_probability_row,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::compact_index::{
    BlockCache, CompactIndex, Index, IndexBuilder, MAX_ROW_BYTES, verify_block,
};
pub use crate::compact_index::{IndexLayout, ReadStatistics, ReaderMemory, ReaderOptions};
use crate::runtime_payload::{Payload, same_file_identity};

use crate::runtime_options::MIB;
pub use crate::runtime_options::{
    CacheStrategy, RuntimeBackend, RuntimeOptions, WORKER_STACK_BYTES,
};
const MAX_BATCH: usize = 128;

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

pub(crate) const MAGIC: &[u8; 8] = b"RNGBPL01";
pub(crate) const FOOTER_BYTES: u64 = 72;
pub(crate) const MAX_METADATA_BYTES: usize = 64 * 1024;
pub(crate) const FALLBACK: &str = "uniform-unseen-and-undefined-v1";
pub(crate) const NAMESPACE: &str = "exact-public-path-v1";
pub(crate) const SEATS: &str = "BTN-SB-BB-UTG-HJ-CO";
pub const TV_TOLERANCE: f64 = 1e-12;

#[derive(Debug, Error)]
pub enum BlueprintError {
    #[error("blueprint I/O: {0}")]
    Io(#[from] io::Error),
    #[error("source policy: {0}")]
    Source(#[from] PolicyDecodeError),
    #[error("blueprint metadata: {0}")]
    Metadata(#[from] serde_json::Error),
    #[error("invalid blueprint: {0}")]
    Invalid(&'static str),
    #[error("incompatible blueprint: {0}")]
    Incompatible(&'static str),
    #[error("blueprint capacity exceeded: {0}")]
    Capacity(&'static str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoding {
    #[default]
    F32,
    U8,
}

/// Independent limits; artifact length and in-memory index have separate ceilings.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ReaderLimits {
    pub max_file_bytes: u64,
    pub max_rows: u64,
    pub max_slots: u64,
    pub max_path: usize,
    pub scratch_bytes: usize,
    pub index_bytes: usize,
    pub card_model_bytes: usize,
}

impl Default for ReaderLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 2 * 1024 * 1024 * 1024,
            max_rows: 20_000_000,
            max_slots: 100_000_000,
            max_path: 244,
            scratch_bytes: 16 * 1024 * 1024,
            index_bytes: 256 * 1024 * 1024,
            card_model_bytes: 2 * 1024 * 1024 * 1024,
        }
    }
}

impl ReaderLimits {
    fn row_scratch(&self) -> Result<usize, BlueprintError> {
        self.max_path
            .checked_mul(size_of::<PathEdge>() + size_of::<PublicEvent>() + 5 * size_of::<Card>())
            .and_then(|bytes| bytes.checked_add(1024))
            .and_then(|bytes| bytes.checked_mul(4))
            .and_then(|bytes| bytes.checked_add(8192))
            .ok_or(BlueprintError::Capacity("row scratch"))
    }

    pub(crate) fn validate(&self) -> Result<(), BlueprintError> {
        if self.max_path > 244 || self.scratch_bytes < self.row_scratch()? {
            return Err(BlueprintError::Capacity("row scratch"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlueprintMetadata {
    pub source: SourceMetadata,
    pub buckets: [u16; 3],
    pub variant: String,
    pub variant_fingerprint: String,
    pub generation: String,
    pub encoding: Encoding,
    pub street_policy_ids: [String; 4],
    pub namespace: String,
    pub byte_order: String,
    pub seat_order: String,
    pub fallback: String,
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl BlueprintMetadata {
    pub(crate) fn validate(&self) -> Result<(), BlueprintError> {
        let rules = reference_rules()?;
        if self.namespace != NAMESPACE
            || self.byte_order != "little-endian"
            || self.seat_order != SEATS
            || self.fallback != FALLBACK
            || self.source.identity.rules != *rules.fingerprint().as_bytes()
            || self.source.identity.menu != *MenuId::SmallV1.digest().as_bytes()
            || !matches!(self.buckets, [4, 4, 4] | [12, 12, 12])
            || self.street_policy_ids != self.source.street_policy_ids().map(str::to_owned)
        {
            return Err(BlueprintError::Incompatible("public or policy identity"));
        }
        match (&*self.variant, self.source.regret_format) {
            ("R1" | "R3", RegretFormat::F64) | ("R2", RegretFormat::DiscountedF64) => {}
            _ => {
                return Err(BlueprintError::Incompatible(
                    "source variant or regret format",
                ));
            }
        }
        self.source
            .regret_format
            .validate()
            .map_err(PolicyDecodeError::from)?;
        if let Some(averaging) = &self.source.averaging {
            averaging.validate(self.source.source_boundary)?;
        }
        if !is_digest(&self.variant_fingerprint)
            || !is_digest(&self.source.policy_digest)
            || self.generation.is_empty()
            || self.generation.len() > 256
            || self.source.identity.stop_after_passes == 0
            || self.source.source_boundary > self.source.identity.stop_after_passes
            || self
                .source
                .rows_by_street
                .into_iter()
                .try_fold(0_u64, u64::checked_add)
                != Some(self.source.rows)
        {
            return Err(BlueprintError::Invalid("source provenance"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EncodedProbabilities {
    F32(Vec<f32>),
    U8(Vec<u8>),
}

impl EncodedProbabilities {
    pub fn decode(&self) -> Result<Vec<f64>, BlueprintError> {
        match self {
            Self::F32(values) => normalize_f32(values),
            Self::U8(values) => {
                if values.is_empty()
                    || values.len() > MAX_MENU_WIDTH
                    || values.iter().map(|&v| u16::from(v)).sum::<u16>() != 255
                {
                    return Err(BlueprintError::Invalid(
                        "byte probability row mass or width",
                    ));
                }
                Ok(values
                    .iter()
                    .map(|&value| f64::from(value) / 255.0)
                    .collect())
            }
        }
    }
}

/// Sum original f32 values in ascending action order after widening to f64.
/// Every action shares the same denominator, including valid uniform source rows.
pub fn normalize_f32(values: &[f32]) -> Result<Vec<f64>, BlueprintError> {
    Ok(normalize_probabilities(values)?)
}

/// Exact integer largest-remainder quantization. The tie rule is canonical index.
pub fn quantize_integer(weights: &[u64]) -> Result<Vec<u8>, BlueprintError> {
    if weights.is_empty() || weights.len() > MAX_MENU_WIDTH {
        return Err(BlueprintError::Invalid("integer weight width"));
    }
    let total: u128 = weights.iter().map(|&w| u128::from(w)).sum();
    if total == 0 {
        return Err(BlueprintError::Invalid("zero weight mass"));
    }
    let mut units = Vec::with_capacity(weights.len());
    let mut remainders = Vec::with_capacity(weights.len());
    for (index, &weight) in weights.iter().enumerate() {
        let numerator = 255 * u128::from(weight);
        units.push((numerator / total) as u8);
        if weight != 0 {
            remainders.push((index, numerator % total));
        }
    }
    remainders.sort_by(|(ai, a), (bi, b)| b.cmp(a).then(ai.cmp(bi)));
    award_units(&mut units, remainders.into_iter().map(|(index, _)| index))?;
    Ok(units)
}

/// For f32 inputs, quotas use widened raw values and a single canonical sum.
/// Numerical rounding tolerance applies only to the independently audited TV bound.
pub fn quantize_f32(values: &[f32]) -> Result<Vec<u8>, BlueprintError> {
    let normalized = normalize_f32(values)?;
    let total: f64 = values.iter().map(|&v| f64::from(v)).sum();
    let mut units = Vec::with_capacity(values.len());
    let mut remainders = Vec::with_capacity(values.len());
    for (index, &value) in values.iter().enumerate() {
        let quota = 255.0 * f64::from(value) / total;
        let floor = quota.floor();
        units.push(floor as u8);
        if value > 0.0 {
            remainders.push((index, quota - floor));
        }
    }
    remainders.sort_by(|(ai, a), (bi, b)| b.total_cmp(a).then(ai.cmp(bi)));
    award_units(&mut units, remainders.into_iter().map(|(index, _)| index))?;
    let tv = total_variation(
        &normalized,
        &EncodedProbabilities::U8(units.clone()).decode()?,
    );
    if tv > values.len() as f64 / 510.0 + TV_TOLERANCE {
        return Err(BlueprintError::Invalid("byte quantization TV bound"));
    }
    Ok(units)
}

fn award_units(
    units: &mut [u8],
    indices: impl Iterator<Item = usize>,
) -> Result<(), BlueprintError> {
    let used: u16 = units.iter().map(|&unit| u16::from(unit)).sum();
    let remaining = 255_u16
        .checked_sub(used)
        .ok_or(BlueprintError::Invalid("quantized quota overflow"))?;
    for index in indices.take(usize::from(remaining)) {
        units[index] = units[index]
            .checked_add(1)
            .ok_or(BlueprintError::Invalid("quantized action overflow"))?;
    }
    if units.iter().map(|&v| u16::from(v)).sum::<u16>() != 255 {
        return Err(BlueprintError::Invalid("quantized quota remainder"));
    }
    Ok(())
}

pub fn total_variation(left: &[f64], right: &[f64]) -> f64 {
    0.5 * left
        .iter()
        .zip(right)
        .map(|(a, b)| (a - b).abs())
        .sum::<f64>()
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlueprintRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub probabilities: EncodedProbabilities,
    pub undefined_average: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowMatch {
    Exact(BlueprintRow),
    UnseenBucket(Vec<Action>),
    UnseenHistory,
}

pub(crate) fn street_index(street: Street) -> usize {
    match street {
        Street::Preflop => 0,
        Street::Flop => 1,
        Street::Turn => 2,
        Street::River => 3,
    }
}

fn read_row(
    reader: &mut impl Read,
    metadata: &BlueprintMetadata,
    limits: &ReaderLimits,
) -> Result<BlueprintRow, BlueprintError> {
    let key = read_key(reader, limits.max_path, metadata.buckets)?;
    let actions = read_actions(reader)?;
    if !(2..=MAX_MENU_WIDTH).contains(&actions.len()) {
        return Err(BlueprintError::Invalid("action width"));
    }
    let probabilities = match metadata.encoding {
        Encoding::F32 => {
            let mut values = Vec::with_capacity(actions.len());
            for _ in &actions {
                let mut bytes = [0; 4];
                reader.read_exact(&mut bytes)?;
                values.push(f32::from_le_bytes(bytes));
            }
            validate_probability_row(&values)?;
            EncodedProbabilities::F32(values)
        }
        Encoding::U8 => {
            let mut values = vec![0; actions.len()];
            reader.read_exact(&mut values)?;
            let encoded = EncodedProbabilities::U8(values);
            encoded.decode()?;
            encoded
        }
    };
    let mut marker = [0];
    reader.read_exact(&mut marker)?;
    let undefined_average = match marker[0] {
        0 => false,
        1 if key.street == Street::Preflop
            && metadata
                .source
                .averaging
                .as_ref()
                .is_some_and(|averaging| averaging.mode.has_preflop()) =>
        {
            let uniform = vec![1.0_f32 / actions.len() as f32; actions.len()];
            let expected = match metadata.encoding {
                Encoding::F32 => EncodedProbabilities::F32(uniform),
                Encoding::U8 => EncodedProbabilities::U8(quantize_f32(&uniform)?),
            };
            if probabilities != expected {
                return Err(BlueprintError::Invalid("undefined-average fallback"));
            }
            true
        }
        _ => return Err(BlueprintError::Invalid("undefined-average marker")),
    };
    Ok(BlueprintRow {
        key,
        actions,
        probabilities,
        undefined_average,
    })
}

fn same_decision(a: &DecisionKey, b: &DecisionKey) -> bool {
    a.street == b.street && a.actor == b.actor && a.path == b.path
}

struct HashReader<R> {
    reader: R,
    hasher: blake3::Hasher,
    row_bytes: [u8; MAX_ROW_BYTES],
    row_len: usize,
    consumed: u64,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.reader.read(buf)?;
        self.hasher.update(&buf[..n]);
        let end = self
            .row_len
            .checked_add(n)
            .ok_or_else(|| io::Error::other("row buffer"))?;
        self.row_bytes
            .get_mut(self.row_len..end)
            .ok_or_else(|| io::Error::other("row buffer"))?
            .copy_from_slice(&buf[..n]);
        self.row_len = end;
        self.consumed += n as u64;
        Ok(n)
    }
}

/// Digest binds the envelope, checked row section, metadata, and metadata length.
pub(crate) fn content_digest(
    rows_hash: &[u8; 32],
    metadata_hash: &[u8; 32],
    length: u64,
) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(MAGIC);
    hash.update(rows_hash);
    hash.update(metadata_hash);
    hash.update(&length.to_le_bytes());
    hash.finalize().to_hex().to_string()
}

#[derive(Debug)]
struct ReadState {
    file: File,
    cache: BlockCache,
    scratch: Vec<u8>,
    statistics: ReadStatistics,
}

impl ReadState {
    fn load_block(
        &mut self,
        digest: &str,
        index: &CompactIndex,
        ordinal: usize,
    ) -> Result<(), BlueprintError> {
        let block = &index.blocks[ordinal];
        let length = block.length()?;
        let bytes = self
            .scratch
            .get_mut(..length)
            .ok_or(BlueprintError::Capacity("block scratch"))?;
        if let Err(error) = self
            .file
            .seek(SeekFrom::Start(block.base))
            .and_then(|_| self.file.read_exact(bytes))
        {
            self.cache.clear();
            return Err(error.into());
        }
        self.statistics.bytes_read += length as u64;
        self.statistics.block_checks += 1;
        if let Err(error) = verify_block(
            digest,
            ordinal,
            block,
            index.row_end(ordinal) - block.first_row,
            bytes,
        ) {
            self.cache.clear();
            return Err(error);
        }
        Ok(())
    }
}

/// Keeps a bounded sorted offset/checksum index and an open, read-only handle. Payloads
/// are read by row on demand, avoiding a retained copy of the entire policy.
#[derive(Debug)]
pub struct Blueprint {
    state: Mutex<ReadState>,
    offsets: Index,
    row_end: u64,
    metadata: BlueprintMetadata,
    digest: String,
    limits: ReaderLimits,
    file_bytes: u64,
    source_path: PathBuf,
    expected_rows_hash: [u8; 32],
    payload: Option<Payload>,
    runtime: Option<RuntimeOptions>,
    cache_shards: Vec<Mutex<BlockCache>>,
    cache_epoch: AtomicU64,
    lock_profiling: AtomicBool,
    independent_cache_bytes: AtomicUsize,
    peak_independent_cache_bytes: AtomicUsize,
    active_workers: AtomicUsize,
    worker_scratch_bytes: usize,
    runtime_remaining_bytes: AtomicUsize,
}

/// Live reservation from the reader's aggregate query and model headroom.
pub(crate) struct RuntimeReservation<'a> {
    remaining: Option<&'a AtomicUsize>,
    bytes: usize,
}

impl Drop for RuntimeReservation<'_> {
    fn drop(&mut self) {
        if let Some(remaining) = self.remaining {
            remaining.fetch_add(self.bytes, Ordering::AcqRel);
        }
    }
}

impl Blueprint {
    pub fn open(path: &Path, limits: ReaderLimits) -> Result<Self, BlueprintError> {
        Self::open_with_options(path, limits, ReaderOptions::default())
    }

    pub fn open_with_options(
        path: &Path,
        limits: ReaderLimits,
        options: ReaderOptions,
    ) -> Result<Self, BlueprintError> {
        Self::open_inner(path, limits, options, None)
    }

    pub fn open_runtime(
        path: &Path,
        limits: ReaderLimits,
        options: RuntimeOptions,
    ) -> Result<Self, BlueprintError> {
        Self::open_inner(path, limits, options.reader, Some(options))
    }

    fn open_inner(
        path: &Path,
        mut limits: ReaderLimits,
        options: ReaderOptions,
        runtime: Option<RuntimeOptions>,
    ) -> Result<Self, BlueprintError> {
        limits.validate()?;
        options.validate()?;
        let info = std::fs::symlink_metadata(path)?;
        if !info.file_type().is_file() {
            return Err(BlueprintError::Invalid("not a regular file"));
        }
        let length = info.len();
        if length > limits.max_file_bytes {
            return Err(BlueprintError::Capacity("artifact file"));
        }
        let mut file = File::open(path)?;
        if !file.metadata()?.is_file() || file.metadata()?.len() != length {
            return Err(BlueprintError::Invalid("file changed before open"));
        }
        let worker_scratch_bytes = if let Some(runtime) = runtime {
            if !(1..=32).contains(&runtime.workers) || runtime.memory_bytes > 448 * MIB {
                return Err(BlueprintError::Capacity("runtime worker or memory ceiling"));
            }
            if runtime.backend != RuntimeBackend::File && options.cache_mib != 0 {
                return Err(BlueprintError::Invalid("snapshot cache must be zero"));
            }
            let block_bytes = if options.layout == IndexLayout::Legacy {
                0
            } else {
                options.block_rows * MAX_ROW_BYTES
            };
            let primary_scratch = limits
                .row_scratch()?
                .checked_add(block_bytes)
                .ok_or(BlueprintError::Capacity("reader scratch"))?;
            // Bound retained rows, decoded action/probability vectors, search states and ids
            // in a maximal ordered row/key batch independently of the scalar decode scratch.
            let batch_scratch = MAX_BATCH
                * (limits.max_path * size_of::<PathEdge>()
                    + MAX_MENU_WIDTH * (size_of::<Action>() + size_of::<f32>() + size_of::<f64>())
                    + 4 * size_of::<BlueprintRow>());
            let scratch = primary_scratch
                .checked_add(batch_scratch)
                .ok_or(BlueprintError::Capacity("worker scratch"))?;
            let worker_bytes = scratch
                .checked_add(WORKER_STACK_BYTES)
                .and_then(|bytes| bytes.checked_mul(runtime.workers))
                .ok_or(BlueprintError::Capacity("worker reservation"))?;
            let payload_bytes = if runtime.backend == RuntimeBackend::File {
                0
            } else {
                usize::try_from(length).map_err(|_| BlueprintError::Capacity("payload"))?
            };
            let available = runtime
                .memory_bytes
                .checked_sub(payload_bytes)
                .and_then(|bytes| bytes.checked_sub(worker_bytes))
                .and_then(|bytes| bytes.checked_sub(primary_scratch))
                .and_then(|bytes| bytes.checked_sub(options.cache_mib * MIB))
                .and_then(|bytes| bytes.checked_sub(MAX_METADATA_BYTES * 2))
                .ok_or(BlueprintError::Capacity("runtime reservation"))?;
            limits.index_bytes = limits.index_bytes.min(available);
            scratch
        } else {
            0
        };
        let payload = match runtime.map(|runtime| runtime.backend) {
            Some(RuntimeBackend::Resident) => {
                Some(Payload::resident(&mut file, length, length as usize)?)
            }
            Some(RuntimeBackend::Mapped) => {
                Some(Payload::mapped(&file, path, length, length as usize)?)
            }
            _ => None,
        };
        let mut cursor = payload.as_ref().map(|payload| Cursor::new(payload.bytes()));
        let input: &mut dyn ReadSeek = match cursor.as_mut() {
            Some(cursor) => cursor,
            None => &mut file,
        };
        let footer_start = length
            .checked_sub(FOOTER_BYTES)
            .ok_or(BlueprintError::Invalid("truncated footer"))?;
        let mut magic = [0; 8];
        input.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(BlueprintError::Incompatible("format version"));
        }
        input.seek(SeekFrom::Start(footer_start))?;
        let mut metadata_len = [0; 8];
        input.read_exact(&mut metadata_len)?;
        let metadata_len = u64::from_le_bytes(metadata_len);
        let mut expected_rows_hash = [0; 32];
        let mut metadata_hash = [0; 32];
        input.read_exact(&mut expected_rows_hash)?;
        input.read_exact(&mut metadata_hash)?;
        let row_end = footer_start
            .checked_sub(metadata_len)
            .filter(|&value| value >= MAGIC.len() as u64)
            .ok_or(BlueprintError::Invalid("metadata offset"))?;
        let metadata_size =
            usize::try_from(metadata_len).map_err(|_| BlueprintError::Capacity("metadata"))?;
        if metadata_size > MAX_METADATA_BYTES || metadata_size > limits.scratch_bytes / 4 {
            return Err(BlueprintError::Capacity("metadata"));
        }
        input.seek(SeekFrom::Start(row_end))?;
        let mut json = vec![0; metadata_size];
        input.read_exact(&mut json)?;
        if blake3::hash(&json).as_bytes() != &metadata_hash {
            return Err(BlueprintError::Invalid("metadata checksum"));
        }
        let metadata: BlueprintMetadata = serde_json::from_slice(&json)?;
        metadata.validate()?;
        if serde_json::to_vec(&metadata)? != json {
            return Err(BlueprintError::Invalid("noncanonical metadata"));
        }
        drop(json);
        let rows = metadata.source.rows;
        let row_bytes = row_end - MAGIC.len() as u64;
        if rows > limits.max_rows || rows > row_bytes / 8 {
            return Err(BlueprintError::Capacity("row count"));
        }
        let count = usize::try_from(rows).map_err(|_| BlueprintError::Capacity("row count"))?;
        let digest = content_digest(&expected_rows_hash, &metadata_hash, metadata_len);
        let block_scratch_budget = limits.scratch_bytes - limits.row_scratch()?;
        let mut offsets = IndexBuilder::new(
            count,
            options,
            &digest,
            limits.index_bytes,
            block_scratch_budget,
        )?;
        input.seek(SeekFrom::Start(MAGIC.len() as u64))?;
        let mut reader = HashReader {
            reader: BufReader::with_capacity(8192, input.take(row_bytes)),
            hasher: blake3::Hasher::new(),
            row_bytes: [0; MAX_ROW_BYTES],
            row_len: 0,
            consumed: 0,
        };
        let rules = reference_rules()?;
        let mut previous: Option<BlueprintRow> = None;
        let mut counts = [0; 4];
        let mut slots = 0_u64;
        for _ in 0..rows {
            let offset = MAGIC.len() as u64 + reader.consumed;
            reader.row_len = 0;
            let row = read_row(&mut reader, &metadata, &limits)?;
            offsets.push(offset, &reader.row_bytes[..reader.row_len])?;
            if previous.as_ref().is_some_and(|prior| prior.key >= row.key) {
                return Err(BlueprintError::Invalid("duplicate or unordered row"));
            }
            if let Some(prior) = previous
                .as_ref()
                .filter(|prior| same_decision(&prior.key, &row.key))
            {
                if prior.actions != row.actions {
                    return Err(BlueprintError::Incompatible("inconsistent action ordering"));
                }
            } else {
                validate_key_and_actions(&row.key, &row.actions, &rules, metadata.buckets)?;
            }
            slots = slots
                .checked_add(row.actions.len() as u64)
                .ok_or(BlueprintError::Capacity("action slots"))?;
            if slots > limits.max_slots {
                return Err(BlueprintError::Capacity("action slots"));
            }
            counts[street_index(row.key.street)] += 1;
            previous = Some(row);
        }
        if reader.consumed != row_bytes || counts != metadata.source.rows_by_street {
            return Err(BlueprintError::Invalid("row lengths or per-street counts"));
        }
        if reader.hasher.finalize().as_bytes() != &expected_rows_hash {
            return Err(BlueprintError::Invalid("rows checksum"));
        }
        let offsets = offsets.finish()?;
        let scratch_size = match &offsets {
            Index::Legacy(_) => 0,
            Index::Compact(index) => index.max_block_bytes,
        };
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(scratch_size)
            .map_err(|_| BlueprintError::Capacity("block scratch"))?;
        if scratch.capacity() > block_scratch_budget
            || (runtime.is_some() && scratch.capacity() > options.block_rows * MAX_ROW_BYTES)
        {
            return Err(BlueprintError::Capacity("block scratch"));
        }
        scratch.resize(scratch_size, 0);
        let block_count = match &offsets {
            Index::Compact(index) => index.blocks.len(),
            Index::Legacy(_) => 0,
        };
        let mut cache_shards = Vec::new();
        let mut primary_cache_mib = options.cache_mib;
        if let Some(runtime) = runtime {
            let budget = options.cache_mib * MIB;
            match runtime.cache_strategy {
                CacheStrategy::LinearFifo => {}
                CacheStrategy::WorkerLocal => {
                    primary_cache_mib = 0;
                    if budget != 0 && block_count * size_of::<u32>() > budget / runtime.workers {
                        return Err(BlueprintError::Capacity("worker cache directory"));
                    }
                }
                CacheStrategy::ShardedShared => {
                    primary_cache_mib = 0;
                    let shards = runtime.workers.min(8);
                    for shard in 0..shards {
                        let blocks = block_count.saturating_sub(shard).div_ceil(shards);
                        cache_shards.push(Mutex::new(BlockCache::indexed(
                            budget / shards,
                            blocks,
                            shards,
                        )?));
                    }
                }
            }
        }
        let independent_cache_bytes = cache_shards.iter_mut().try_fold(0, |sum, shard| {
            shard
                .get_mut()
                .map(|cache| sum + cache.bytes())
                .map_err(|_| BlueprintError::Invalid("cache lock"))
        })?;
        let blueprint = Self {
            state: Mutex::new(ReadState {
                file,
                cache: BlockCache::new(primary_cache_mib),
                scratch,
                statistics: ReadStatistics::default(),
            }),
            offsets,
            row_end,
            metadata,
            digest,
            limits,
            file_bytes: length,
            source_path: path.canonicalize()?,
            expected_rows_hash,
            payload,
            runtime,
            cache_shards,
            cache_epoch: AtomicU64::new(0),
            lock_profiling: AtomicBool::new(false),
            independent_cache_bytes: AtomicUsize::new(independent_cache_bytes),
            peak_independent_cache_bytes: AtomicUsize::new(independent_cache_bytes),
            active_workers: AtomicUsize::new(0),
            worker_scratch_bytes,
            runtime_remaining_bytes: AtomicUsize::new(0),
        };
        if let Some(headroom) = blueprint.initial_runtime_headroom_bytes()? {
            blueprint
                .runtime_remaining_bytes
                .store(headroom, Ordering::Release);
        }
        Ok(blueprint)
    }

    pub fn metadata(&self) -> &BlueprintMetadata {
        &self.metadata
    }
    pub fn digest(&self) -> &str {
        &self.digest
    }
    pub fn limits(&self) -> &ReaderLimits {
        &self.limits
    }
    pub fn index_bytes(&self) -> usize {
        self.offsets.bytes()
    }
    pub fn memory_usage(&self) -> Result<ReaderMemory, BlueprintError> {
        let state = self
            .state
            .lock()
            .map_err(|_| BlueprintError::Invalid("reader lock"))?;
        let cache_bytes =
            state.cache.bytes() + self.independent_cache_bytes.load(Ordering::Acquire);
        let runtime = self.runtime;
        let backend = runtime.map_or(RuntimeBackend::File, |options| options.backend);
        let payload = self.payload.as_ref().map_or(0, Payload::memory_bytes);
        Ok(ReaderMemory {
            index_bytes: self.index_bytes(),
            cache_bytes,
            scratch_bytes: state.scratch.capacity() + self.limits.row_scratch()?,
            peak_cache_bytes: state
                .statistics
                .peak_cache_bytes
                .max(self.peak_independent_cache_bytes.load(Ordering::Acquire)),
            payload_bytes: if backend == RuntimeBackend::Resident {
                payload
            } else {
                0
            },
            mapped_bytes: if backend == RuntimeBackend::Mapped {
                payload
            } else {
                0
            },
            worker_stack_bytes: runtime.map_or(0, |runtime| runtime.workers * WORKER_STACK_BYTES),
            worker_scratch_bytes: runtime
                .map_or(0, |runtime| runtime.workers * self.worker_scratch_bytes),
            worker_cache_budget: runtime
                .filter(|r| r.cache_strategy != CacheStrategy::LinearFifo)
                .map_or(0, |r| r.reader.cache_mib * MIB),
        })
    }

    pub fn read_statistics(&self) -> Result<ReadStatistics, BlueprintError> {
        let state = self
            .state
            .lock()
            .map_err(|_| BlueprintError::Invalid("reader lock"))?;
        let mut statistics = state.statistics;
        statistics.peak_cache_bytes = statistics
            .peak_cache_bytes
            .max(self.peak_independent_cache_bytes.load(Ordering::Acquire));
        Ok(statistics)
    }

    pub fn file_bytes(&self) -> u64 {
        self.file_bytes
    }
    pub fn row_count(&self) -> usize {
        self.offsets.len()
    }

    pub(crate) fn revalidate_envelope(&self) -> Result<(), BlueprintError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| BlueprintError::Invalid("reader lock"))?;
        if let Err(error) = self.verify_envelope(&mut state.file) {
            state.cache.clear();
            drop(state);
            if self.runtime.is_some() {
                self.invalidate_caches()?;
            }
            return Err(error);
        }
        state.statistics.bytes_read += self.file_bytes - self.row_end + MAGIC.len() as u64;
        Ok(())
    }

    /// Check deployment equivalence, retaining the distinct run provenance.
    /// Callers must also verify the expected schedule and generation identities.
    pub fn compare_f32_policy(&self, other: &Self) -> Result<(), BlueprintError> {
        let mut reference = self.metadata.clone();
        let candidate = &other.metadata;
        if reference.encoding != Encoding::F32 || candidate.encoding != Encoding::F32 {
            return Err(BlueprintError::Incompatible("f32 policy comparison"));
        }
        // These fields describe how the source was produced, rather than the
        // policy that will be served. All other metadata must match.
        reference.source.identity.experiment = candidate.source.identity.experiment;
        reference.source.identity.stop_after_passes = candidate.source.identity.stop_after_passes;
        reference
            .source
            .policy_digest
            .clone_from(&candidate.source.policy_digest);
        reference
            .variant_fingerprint
            .clone_from(&candidate.variant_fingerprint);
        reference.generation.clone_from(&candidate.generation);
        if &reference != candidate || self.row_count() != other.row_count() {
            return Err(BlueprintError::Incompatible("policy comparison metadata"));
        }
        self.revalidate_envelope()?;
        other.revalidate_envelope()?;
        for index in 0..self.row_count() {
            let left = self.row_at_strict(index)?;
            let right = other.row_at_strict(index)?;
            let (EncodedProbabilities::F32(left_bits), EncodedProbabilities::F32(right_bits)) =
                (&left.probabilities, &right.probabilities)
            else {
                return Err(BlueprintError::Incompatible("policy comparison encoding"));
            };
            if left.key != right.key
                || left.actions != right.actions
                || left.undefined_average != right.undefined_average
                || left_bits.len() != right_bits.len()
                || left_bits
                    .iter()
                    .zip(right_bits)
                    .any(|(a, b)| a.to_bits() != b.to_bits())
            {
                return Err(BlueprintError::Incompatible("policy comparison row"));
            }
        }
        Ok(())
    }

    pub fn runtime_options(&self) -> Option<RuntimeOptions> {
        self.runtime
    }

    fn initial_runtime_headroom_bytes(&self) -> Result<Option<usize>, BlueprintError> {
        let Some(runtime) = self.runtime else {
            return Ok(None);
        };
        let memory = self.memory_usage()?;
        let headroom = runtime
            .memory_bytes
            .checked_sub(memory.index_bytes)
            .and_then(|bytes| bytes.checked_sub(memory.payload_bytes))
            .and_then(|bytes| bytes.checked_sub(memory.mapped_bytes))
            .and_then(|bytes| bytes.checked_sub(memory.scratch_bytes))
            .and_then(|bytes| bytes.checked_sub(memory.worker_stack_bytes))
            .and_then(|bytes| bytes.checked_sub(memory.worker_scratch_bytes))
            .and_then(|bytes| bytes.checked_sub(runtime.reader.cache_mib * MIB))
            .and_then(|bytes| bytes.checked_sub(MAX_METADATA_BYTES * 2))
            .ok_or(BlueprintError::Capacity("runtime headroom"))?;
        Ok(Some(headroom))
    }

    /// Bytes currently available for model, query buffers and other runtime state.
    pub fn runtime_headroom_bytes(&self) -> Result<Option<usize>, BlueprintError> {
        Ok(self
            .runtime
            .map(|_| self.runtime_remaining_bytes.load(Ordering::Acquire)))
    }

    pub(crate) fn reserve_runtime_bytes(
        &self,
        bytes: usize,
    ) -> Result<RuntimeReservation<'_>, BlueprintError> {
        let remaining = self.runtime.map(|_| &self.runtime_remaining_bytes);
        if let Some(remaining) = remaining {
            remaining
                .try_update(Ordering::AcqRel, Ordering::Acquire, |available| {
                    available.checked_sub(bytes)
                })
                .map_err(|_| BlueprintError::Capacity("runtime query reservation"))?;
        }
        Ok(RuntimeReservation { remaining, bytes })
    }

    pub fn set_lock_profiling(&self, enabled: bool) {
        self.lock_profiling.store(enabled, Ordering::Relaxed);
    }

    pub fn worker(&self) -> Result<WorkerSession<'_>, BlueprintError> {
        let runtime = self.runtime.unwrap_or(RuntimeOptions {
            workers: 32,
            ..RuntimeOptions::default()
        });
        self.active_workers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < runtime.workers).then_some(count + 1)
            })
            .map_err(|_| BlueprintError::Capacity("worker count"))?;
        let mut worker = WorkerSession {
            blueprint: self,
            file: None,
            scratch: Vec::new(),
            cache: BlockCache::new(0),
            epoch: self.cache_epoch.load(Ordering::Acquire),
            statistics: ReadStatistics::default(),
        };
        if runtime.backend == RuntimeBackend::File
            && runtime.cache_strategy != CacheStrategy::LinearFifo
        {
            let state = self
                .state
                .lock()
                .map_err(|_| BlueprintError::Invalid("reader lock"))?;
            #[cfg(unix)]
            let file = state.file.try_clone()?;
            #[cfg(not(unix))]
            let mut file = File::open(&self.source_path)?;
            same_file_identity(&state.file, &file)?;
            drop(state);
            #[cfg(not(unix))]
            self.verify_envelope(&mut file)?;
            let (scratch, blocks) = match &self.offsets {
                Index::Legacy(_) => (0, 0),
                Index::Compact(index) => (index.max_block_bytes, index.blocks.len()),
            };
            worker
                .scratch
                .try_reserve_exact(scratch)
                .map_err(|_| BlueprintError::Capacity("worker scratch"))?;
            if worker.scratch.capacity() > runtime.reader.block_rows * MAX_ROW_BYTES {
                return Err(BlueprintError::Capacity("worker scratch allocation"));
            }
            worker.scratch.resize(scratch, 0);
            if runtime.cache_strategy == CacheStrategy::WorkerLocal {
                worker.cache = BlockCache::indexed(
                    runtime.reader.cache_mib * MIB / runtime.workers,
                    blocks,
                    1,
                )?;
                self.cache_changed(0, worker.cache.bytes());
            }
            worker.file = Some(file);
        }
        Ok(worker)
    }

    pub fn invalidate_caches(&self) -> Result<(), BlueprintError> {
        self.cache_epoch.fetch_add(1, Ordering::AcqRel);
        self.state
            .lock()
            .map_err(|_| BlueprintError::Invalid("reader lock"))?
            .cache
            .clear();
        for cache in &self.cache_shards {
            let mut cache = cache
                .lock()
                .map_err(|_| BlueprintError::Invalid("cache lock"))?;
            let before = cache.bytes();
            cache.clear();
            self.cache_changed(before, cache.bytes());
        }
        Ok(())
    }

    fn cache_changed(&self, before: usize, after: usize) {
        if after >= before {
            let added = after - before;
            if added != 0 {
                let total = self
                    .independent_cache_bytes
                    .fetch_add(added, Ordering::AcqRel)
                    + added;
                self.peak_independent_cache_bytes
                    .fetch_max(total, Ordering::AcqRel);
            }
        } else {
            self.independent_cache_bytes
                .fetch_sub(before - after, Ordering::AcqRel);
        }
    }

    /// Check the currently named source without allocating a second index or payload.
    pub fn audit_source(&self) -> Result<(), BlueprintError> {
        let audit = || {
            let mut file = File::open(&self.source_path)?;
            self.verify_envelope(&mut file)?;
            file.seek(SeekFrom::Start(MAGIC.len() as u64))?;
            let mut remaining = self.row_end - MAGIC.len() as u64;
            let mut hash = blake3::Hasher::new();
            let mut buffer = [0; 8192];
            while remaining != 0 {
                let size = remaining.min(buffer.len() as u64) as usize;
                file.read_exact(&mut buffer[..size])?;
                hash.update(&buffer[..size]);
                remaining -= size as u64;
            }
            if hash.finalize().as_bytes() != &self.expected_rows_hash {
                return Err(BlueprintError::Invalid("rows checksum"));
            }
            self.verify_envelope(&mut file)
        };
        let result = audit();
        if result.is_err() {
            self.invalidate_caches()?;
        }
        result
    }

    pub fn row_at(&self, index: usize) -> Result<BlueprintRow, BlueprintError> {
        if let Some(payload) = &self.payload {
            return self.snapshot_row(index, payload.bytes());
        }
        let result = self.read_indexed_row(index, false);
        if result.is_err() && self.runtime.is_some() {
            self.invalidate_caches()?;
        }
        result
    }

    fn snapshot_row(&self, row: usize, payload: &[u8]) -> Result<BlueprintRow, BlueprintError> {
        let slice = |start: u64, end: u64| -> Result<&[u8], BlueprintError> {
            let start =
                usize::try_from(start).map_err(|_| BlueprintError::Invalid("snapshot offset"))?;
            let end =
                usize::try_from(end).map_err(|_| BlueprintError::Invalid("snapshot offset"))?;
            payload
                .get(start..end)
                .ok_or(BlueprintError::Invalid("snapshot bounds"))
        };
        let bytes = match &self.offsets {
            Index::Legacy(rows) => {
                let entry = rows.get(row).ok_or(BlueprintError::Invalid("row index"))?;
                let end = rows.get(row + 1).map_or(self.row_end, |entry| entry.offset);
                slice(entry.offset, end)?
            }
            Index::Compact(index) => {
                let ordinal = index.block_for(row)?;
                let block = &index.blocks[ordinal];
                index.row_bytes(ordinal, row, slice(block.base, block.end)?)?
            }
        };
        self.decode_row(bytes)
    }

    /// Bypass the immutable verified cache and check bytes currently on the open file.
    pub fn row_at_strict(&self, index: usize) -> Result<BlueprintRow, BlueprintError> {
        let result = self.read_indexed_row(index, true);
        if result.is_err() && self.runtime.is_some() {
            self.invalidate_caches()?;
        }
        result
    }

    fn read_indexed_row(&self, row: usize, strict: bool) -> Result<BlueprintRow, BlueprintError> {
        let start = self
            .lock_profiling
            .load(Ordering::Relaxed)
            .then(Instant::now);
        let mut state = self
            .state
            .lock()
            .map_err(|_| BlueprintError::Invalid("reader lock"))?;
        if let Some(start) = start {
            state.statistics.lock_wait_ns +=
                start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        }
        match &self.offsets {
            Index::Legacy(rows) => {
                let entry = rows.get(row).ok_or(BlueprintError::Invalid("row index"))?;
                let end = rows.get(row + 1).map_or(self.row_end, |row| row.offset);
                state.file.seek(SeekFrom::Start(entry.offset))?;
                let mut bytes = [0; MAX_ROW_BYTES];
                let length = usize::try_from(end - entry.offset)
                    .map_err(|_| BlueprintError::Capacity("row buffer"))?;
                let reader = bytes
                    .get_mut(..length)
                    .ok_or(BlueprintError::Capacity("row buffer"))?;
                state.file.read_exact(reader)?;
                state.statistics.bytes_read += length as u64;
                if blake3::hash(reader).as_bytes() != &entry.checksum {
                    return Err(BlueprintError::Invalid("row checksum"));
                }
                drop(state);
                self.decode_row(reader)
            }
            Index::Compact(index) => {
                let ordinal = index.block_for(row)?;
                let ReadState {
                    cache, statistics, ..
                } = &mut *state;
                if !strict && let Some(bytes) = cache.get(ordinal) {
                    statistics.cache_hits += 1;
                    return self.decode_row(index.row_bytes(ordinal, row, bytes)?);
                }
                if !strict {
                    statistics.cache_misses += 1;
                }
                state.load_block(&self.digest, index, ordinal)?;
                let ReadState {
                    cache,
                    statistics,
                    scratch,
                    ..
                } = &mut *state;
                let bytes = &scratch[..index.blocks[ordinal].length()?];
                let result = self.decode_row(index.row_bytes(ordinal, row, bytes)?)?;
                if !strict {
                    cache.insert(ordinal, bytes, statistics)?;
                }
                Ok(result)
            }
        }
    }

    fn decode_row(&self, mut reader: &[u8]) -> Result<BlueprintRow, BlueprintError> {
        let row = read_row(&mut reader, &self.metadata, &self.limits)?;
        if !reader.is_empty() {
            return Err(BlueprintError::Invalid("row boundary"));
        }
        Ok(row)
    }

    /// Search for a public prefix regardless of the following decisions or buckets.
    pub fn contains_prefix(&self, path: &[PathEdge]) -> Result<bool, BlueprintError> {
        Ok(self.prefix_witness(path)?.is_some())
    }

    /// Return a complete stored key witnessing a prefix, which need not have its own row.
    pub fn prefix_witness(&self, path: &[PathEdge]) -> Result<Option<DecisionKey>, BlueprintError> {
        let mut low = 0;
        let mut high = self.row_count();
        while low < high {
            let index = low + (high - low) / 2;
            let row = self.row_at(index)?;
            if row.key.path.starts_with(path) {
                return Ok(Some(row.key));
            }
            if row
                .key
                .path
                .iter()
                .map(|edge| edge.encoded())
                .cmp(path.iter().map(|edge| edge.encoded()))
                .is_lt()
            {
                low = index + 1;
            } else {
                high = index;
            }
        }
        Ok(None)
    }

    /// All recorded buckets for the exact public decision, including undefined rows.
    pub fn sibling_buckets(&self, key: &DecisionKey) -> Result<Vec<(u16, bool)>, BlueprintError> {
        let mut first = key.clone();
        first.bucket = 0;
        let mut low = 0;
        let mut high = self.row_count();
        while low < high {
            let index = low + (high - low) / 2;
            if self.row_at(index)?.key < first {
                low = index + 1;
            } else {
                high = index;
            }
        }
        let mut siblings = Vec::new();
        for index in low..self.row_count() {
            let row = self.row_at(index)?;
            if !same_decision(&row.key, key) {
                break;
            }
            siblings.push((row.key.bucket, row.undefined_average));
        }
        Ok(siblings)
    }

    /// Recheck the envelope on the open file before an integrity-sensitive scan.
    fn verify_envelope(&self, file: &mut File) -> Result<(), BlueprintError> {
        if file.metadata()?.len() != self.file_bytes {
            return Err(BlueprintError::Invalid("file length changed"));
        }
        let mut magic = [0; 8];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(BlueprintError::Invalid("file magic changed"));
        }
        let footer_start = self.file_bytes - FOOTER_BYTES;
        file.seek(SeekFrom::Start(footer_start))?;
        let mut len = [0; 8];
        let mut rows_hash = [0; 32];
        let mut metadata_hash = [0; 32];
        file.read_exact(&mut len)?;
        file.read_exact(&mut rows_hash)?;
        file.read_exact(&mut metadata_hash)?;
        let len = u64::from_le_bytes(len);
        if footer_start.checked_sub(len) != Some(self.row_end)
            || content_digest(&rows_hash, &metadata_hash, len) != self.digest
        {
            return Err(BlueprintError::Invalid("file footer changed"));
        }
        file.seek(SeekFrom::Start(self.row_end))?;
        let mut hash = blake3::Hasher::new();
        let mut remaining = len as usize;
        let mut buffer = [0; 8192];
        while remaining != 0 {
            let count = remaining.min(buffer.len());
            file.read_exact(&mut buffer[..count])?;
            hash.update(&buffer[..count]);
            remaining -= count;
        }
        if hash.finalize().as_bytes() != &metadata_hash {
            return Err(BlueprintError::Invalid("metadata checksum"));
        }
        Ok(())
    }

    /// Strict scan in file order, always bypassing cached blocks.
    pub fn scan_rows(&self, visit: impl FnMut(&BlueprintRow)) -> Result<(), BlueprintError> {
        if self.payload.is_some() {
            self.audit_source()?;
        }
        let result = self.scan_open_file(visit);
        if result.is_err() && self.runtime.is_some() {
            self.invalidate_caches()?;
        }
        result
    }

    fn scan_open_file(&self, mut visit: impl FnMut(&BlueprintRow)) -> Result<(), BlueprintError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| BlueprintError::Invalid("reader lock"))?;
        if let Err(error) = self.verify_envelope(&mut state.file) {
            state.cache.clear();
            return Err(error);
        }
        state.statistics.bytes_read += self.file_bytes - self.row_end + MAGIC.len() as u64;
        let Index::Legacy(rows) = &self.offsets else {
            if let Index::Compact(index) = &self.offsets {
                for (ordinal, block) in index.blocks.iter().enumerate() {
                    state.load_block(&self.digest, index, ordinal)?;
                    let bytes = &state.scratch[..block.length()?];
                    for row in block.first_row..index.row_end(ordinal) {
                        visit(&self.decode_row(index.row_bytes(ordinal, row, bytes)?)?);
                    }
                }
            }
            return Ok(());
        };
        let start = MAGIC.len() as u64;
        state.file.seek(SeekFrom::Start(start))?;
        let mut reader = HashReader {
            reader: BufReader::with_capacity(8192, (&mut state.file).take(self.row_end - start)),
            hasher: blake3::Hasher::new(),
            row_bytes: [0; MAX_ROW_BYTES],
            row_len: 0,
            consumed: 0,
        };
        for entry in rows {
            reader.row_len = 0;
            let row = read_row(&mut reader, &self.metadata, &self.limits)?;
            if blake3::hash(&reader.row_bytes[..reader.row_len]).as_bytes() != &entry.checksum {
                return Err(BlueprintError::Invalid("sequential row checksum"));
            }
            visit(&row);
        }
        if reader.consumed != self.row_end - start || reader.read(&mut [0])? != 0 {
            return Err(BlueprintError::Invalid("sequential row boundary"));
        }
        state.statistics.bytes_read += self.row_end - start;
        Ok(())
    }

    pub fn find(&self, key: &DecisionKey) -> Result<RowMatch, BlueprintError> {
        find_row(self.row_count(), key, |index| self.row_at(index))
    }
}

fn find_row(
    count: usize,
    key: &DecisionKey,
    mut read: impl FnMut(usize) -> Result<BlueprintRow, BlueprintError>,
) -> Result<RowMatch, BlueprintError> {
    let mut low = 0;
    let mut high = count;
    let mut neighbor = None;
    while low < high {
        let index = low + (high - low) / 2;
        let row = read(index)?;
        match row.key.cmp(key) {
            std::cmp::Ordering::Equal => return Ok(RowMatch::Exact(row)),
            std::cmp::Ordering::Less => low = index + 1,
            std::cmp::Ordering::Greater => high = index,
        }
        if same_decision(&row.key, key) {
            neighbor = Some(row.actions);
        }
    }
    Ok(neighbor.map_or(RowMatch::UnseenHistory, RowMatch::UnseenBucket))
}

/// A bounded session shares only validated metadata and indexes with other workers.
#[derive(Debug)]
pub struct WorkerSession<'a> {
    blueprint: &'a Blueprint,
    file: Option<File>,
    scratch: Vec<u8>,
    cache: BlockCache,
    epoch: u64,
    statistics: ReadStatistics,
}

fn read_at(file: &File, mut bytes: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        #[cfg(unix)]
        let read = std::os::unix::fs::FileExt::read_at(file, bytes, offset);
        #[cfg(windows)]
        let read = std::os::windows::fs::FileExt::seek_read(file, bytes, offset);
        #[cfg(not(any(unix, windows)))]
        let read = (&*file)
            .seek(SeekFrom::Start(offset))
            .and_then(|_| (&*file).read(bytes));
        match read {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(count) => {
                offset = offset
                    .checked_add(count as u64)
                    .ok_or_else(|| io::Error::other("read offset overflow"))?;
                bytes = &mut bytes[count..];
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

impl<'a> WorkerSession<'a> {
    pub fn blueprint(&self) -> &'a Blueprint {
        self.blueprint
    }

    pub fn statistics(&self) -> ReadStatistics {
        self.statistics
    }

    pub fn cache_bytes(&self) -> usize {
        self.cache.bytes()
    }

    pub fn find(&mut self, key: &DecisionKey) -> Result<RowMatch, BlueprintError> {
        find_row(self.blueprint.row_count(), key, |row| self.row_at(row))
    }

    pub fn row_at(&mut self, row: usize) -> Result<BlueprintRow, BlueprintError> {
        self.read_row(row, &mut None)
    }

    /// Advance independent binary searches in rounds, grouping row checks by block.
    pub fn find_batch(
        &mut self,
        keys: &[DecisionKey],
    ) -> Result<Vec<Result<RowMatch, BlueprintError>>, BlueprintError> {
        if keys.is_empty() || keys.len() > MAX_BATCH {
            return Err(BlueprintError::Capacity("key batch"));
        }
        struct Search {
            low: usize,
            high: usize,
            neighbor: Option<Vec<Action>>,
            result: Option<Result<RowMatch, BlueprintError>>,
        }
        let count = self.blueprint.row_count();
        let mut searches: Vec<_> = keys
            .iter()
            .map(|_| Search {
                low: 0,
                high: count,
                neighbor: None,
                result: None,
            })
            .collect();
        let mut active = Vec::with_capacity(keys.len());
        let mut rows = Vec::with_capacity(keys.len());
        loop {
            active.clear();
            rows.clear();
            for (id, search) in searches.iter_mut().enumerate() {
                if search.result.is_some() {
                    continue;
                }
                if search.low == search.high {
                    search.result = Some(Ok(search
                        .neighbor
                        .take()
                        .map_or(RowMatch::UnseenHistory, RowMatch::UnseenBucket)));
                    continue;
                }
                active.push(id);
                rows.push(search.low + (search.high - search.low) / 2);
            }
            if active.is_empty() {
                break;
            }
            let results = self.rows_at(&rows)?;
            for ((&id, &index), result) in active.iter().zip(&rows).zip(results) {
                let search = &mut searches[id];
                let row = match result {
                    Ok(row) => row,
                    Err(error) => {
                        search.result = Some(Err(error));
                        continue;
                    }
                };
                match row.key.cmp(&keys[id]) {
                    std::cmp::Ordering::Equal => {
                        search.result = Some(Ok(RowMatch::Exact(row)));
                        continue;
                    }
                    std::cmp::Ordering::Less => search.low = index + 1,
                    std::cmp::Ordering::Greater => search.high = index,
                }
                if same_decision(&row.key, &keys[id]) {
                    search.neighbor = Some(row.actions);
                }
            }
        }
        Ok(searches
            .into_iter()
            .map(|search| search.result.expect("all searches finished"))
            .collect())
    }

    pub fn rows_at(
        &mut self,
        rows: &[usize],
    ) -> Result<Vec<Result<BlueprintRow, BlueprintError>>, BlueprintError> {
        if rows.is_empty() || rows.len() > MAX_BATCH {
            return Err(BlueprintError::Capacity("row batch"));
        }
        let mut order: Vec<_> = (0..rows.len()).collect();
        order.sort_unstable_by_key(|&index| rows[index]);
        let mut results: Vec<_> = rows.iter().map(|_| None).collect();
        let mut loaded = None;
        for index in order {
            results[index] = Some(self.read_row(rows[index], &mut loaded));
        }
        Ok(results
            .into_iter()
            .map(|result| result.expect("every request dispatched"))
            .collect())
    }

    fn read_row(
        &mut self,
        row: usize,
        loaded: &mut Option<usize>,
    ) -> Result<BlueprintRow, BlueprintError> {
        let blueprint = self.blueprint;
        if self.file.is_none() {
            return blueprint.row_at(row);
        }
        let epoch = blueprint.cache_epoch.load(Ordering::Acquire);
        if epoch != self.epoch {
            self.clear_local_cache();
            *loaded = None;
            self.epoch = epoch;
        }
        let result = self.read_independent(row, loaded);
        if result.is_err() {
            *loaded = None;
            self.clear_local_cache();
            blueprint.invalidate_caches()?;
        }
        result
    }

    fn clear_local_cache(&mut self) {
        let before = self.cache.bytes();
        self.cache.clear();
        self.blueprint.cache_changed(before, self.cache.bytes());
    }

    fn read_independent(
        &mut self,
        row: usize,
        loaded: &mut Option<usize>,
    ) -> Result<BlueprintRow, BlueprintError> {
        let blueprint = self.blueprint;
        let file = self.file.as_ref().expect("independent handle");
        let Index::Compact(index) = &blueprint.offsets else {
            let Index::Legacy(rows) = &blueprint.offsets else {
                unreachable!()
            };
            let entry = rows.get(row).ok_or(BlueprintError::Invalid("row index"))?;
            let end = rows
                .get(row + 1)
                .map_or(blueprint.row_end, |entry| entry.offset);
            let mut buffer = [0; MAX_ROW_BYTES];
            let length = usize::try_from(end - entry.offset)
                .map_err(|_| BlueprintError::Capacity("row buffer"))?;
            let bytes = buffer
                .get_mut(..length)
                .ok_or(BlueprintError::Capacity("row buffer"))?;
            read_at(file, bytes, entry.offset)?;
            self.statistics.bytes_read += bytes.len() as u64;
            if blake3::hash(bytes).as_bytes() != &entry.checksum {
                return Err(BlueprintError::Invalid("row checksum"));
            }
            return blueprint.decode_row(bytes);
        };
        let ordinal = index.block_for(row)?;
        let block = &index.blocks[ordinal];
        let length = block.length()?;
        if *loaded == Some(ordinal) {
            return blueprint.decode_row(index.row_bytes(ordinal, row, &self.scratch[..length])?);
        }
        let shared = blueprint
            .cache_shards
            .get(ordinal % blueprint.cache_shards.len().max(1));
        if let Some(shared) = shared {
            let start = blueprint
                .lock_profiling
                .load(Ordering::Relaxed)
                .then(Instant::now);
            let cache = shared
                .lock()
                .map_err(|_| BlueprintError::Invalid("cache lock"))?;
            if let Some(start) = start {
                self.statistics.lock_wait_ns +=
                    start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            }
            if let Some(bytes) = cache.get(ordinal) {
                let mut row_buffer = [0; MAX_ROW_BYTES];
                let bytes = index.row_bytes(ordinal, row, bytes)?;
                let target = row_buffer
                    .get_mut(..bytes.len())
                    .ok_or(BlueprintError::Capacity("row buffer"))?;
                target.copy_from_slice(bytes);
                drop(cache);
                self.statistics.cache_hits += 1;
                return blueprint.decode_row(target);
            }
        } else if let Some(bytes) = self.cache.get(ordinal) {
            self.statistics.cache_hits += 1;
            return blueprint.decode_row(index.row_bytes(ordinal, row, bytes)?);
        }
        self.statistics.cache_misses += 1;
        let bytes = self
            .scratch
            .get_mut(..length)
            .ok_or(BlueprintError::Capacity("block scratch"))?;
        read_at(file, bytes, block.base)?;
        self.statistics.bytes_read += length as u64;
        self.statistics.block_checks += 1;
        verify_block(
            &blueprint.digest,
            ordinal,
            block,
            index.row_end(ordinal) - block.first_row,
            bytes,
        )?;
        let result = blueprint.decode_row(index.row_bytes(ordinal, row, bytes)?)?;
        if let Some(shared) = shared {
            let start = blueprint
                .lock_profiling
                .load(Ordering::Relaxed)
                .then(Instant::now);
            let mut cache = shared
                .lock()
                .map_err(|_| BlueprintError::Invalid("cache lock"))?;
            if let Some(start) = start {
                self.statistics.lock_wait_ns +=
                    start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            }
            if self.epoch != blueprint.cache_epoch.load(Ordering::Acquire) {
                *loaded = None;
                return Ok(result);
            }
            if cache.get(ordinal).is_some() {
                self.statistics.duplicate_loads += 1;
            } else {
                let before = cache.bytes();
                let insert = cache.insert(ordinal, bytes, &mut self.statistics);
                blueprint.cache_changed(before, cache.bytes());
                insert?;
            }
        } else {
            if self.epoch != blueprint.cache_epoch.load(Ordering::Acquire) {
                *loaded = None;
                return Ok(result);
            }
            let before = self.cache.bytes();
            let insert = self.cache.insert(ordinal, bytes, &mut self.statistics);
            blueprint.cache_changed(before, self.cache.bytes());
            insert?;
        }
        *loaded = Some(ordinal);
        Ok(result)
    }
}

impl Drop for WorkerSession<'_> {
    fn drop(&mut self) {
        let cache_bytes = self.cache.bytes();
        self.cache = BlockCache::new(0);
        self.scratch = Vec::new();
        self.file = None;
        self.blueprint.cache_changed(cache_bytes, 0);
        if let Ok(mut state) = self.blueprint.state.lock() {
            let stats = &mut state.statistics;
            stats.bytes_read += self.statistics.bytes_read;
            stats.block_checks += self.statistics.block_checks;
            stats.cache_hits += self.statistics.cache_hits;
            stats.cache_misses += self.statistics.cache_misses;
            stats.cache_evictions += self.statistics.cache_evictions;
            stats.duplicate_loads += self.statistics.duplicate_loads;
            stats.lock_wait_ns += self.statistics.lock_wait_ns;
            stats.peak_cache_bytes = stats.peak_cache_bytes.max(self.statistics.peak_cache_bytes);
        }
        self.blueprint.active_workers.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support() {
        assert_eq!(quantize_integer(&[5, 3, 2]).unwrap(), [128, 76, 51]);
        assert_eq!(quantize_integer(&[1, 1]).unwrap(), [128, 127]);
        assert_eq!(quantize_integer(&[1]).unwrap(), [255]);
        assert_eq!(quantize_integer(&[0, 1, 0]).unwrap(), [0, 255, 0]);
        assert_eq!(quantize_f32(&[f32::MIN_POSITIVE, 1.0]).unwrap(), [0, 255]);
        assert_eq!(quantize_f32(&[1.0 / 4.0; 4]).unwrap(), [64, 64, 64, 63]);
        assert!(quantize_integer(&[0, 0]).is_err());
        assert!(quantize_f32(&[0.0, 0.0]).is_err());
        assert!(quantize_f32(&[f32::NAN, 1.0]).is_err());
        let uniform = vec![1.0 / MAX_MENU_WIDTH as f32; MAX_MENU_WIDTH];
        let bytes = quantize_f32(&uniform).unwrap();
        assert_eq!(bytes.iter().map(|&n| u16::from(n)).sum::<u16>(), 255);
        let tv = total_variation(
            &normalize_f32(&uniform).unwrap(),
            &EncodedProbabilities::U8(bytes).decode().unwrap(),
        );
        assert!(tv <= MAX_MENU_WIDTH as f64 / 510.0 + TV_TOLERANCE);
    }
}
