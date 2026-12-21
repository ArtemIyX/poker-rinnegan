//! Native resident v1 checkpoint framing and bounded streaming reconstruction.
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    mem::size_of,
    path::Path,
    sync::atomic::Ordering,
    time::Instant,
};

use serde::{Deserialize, Serialize};

use crate::{
    ActionToken, Descriptor, Edge, Namespace, PackedKey, ResidentLimits, ResidentStore, StoreError,
    arena::MAX_WIDTH,
    capacity::{add, check, product},
    prefix::PrefixNode,
    shard::{IndexSlot, Placement, ProbeOutcome},
};

pub const MAGIC: [u8; 8] = *b"RINRES01";
pub const HEADER_BYTES: usize = 64;
pub const MANIFEST_MAX_BYTES: usize = 32 * 1024;
/// Covers bounded JSON parse amplification, codec buffers and fixed scratch.
pub const CODEC_OTHER_SCRATCH_BYTES: usize = 2 * 1024 * 1024;
const BUFFER_BYTES: usize = 64 * 1024;
const HISTORY_WIDTH: usize = 18;
const ROW_WIDTH: usize = 16 + MAX_WIDTH * 9;
const REGRET_WIDTH: usize = 8;
const WIDTHS: [usize; 3] = [HISTORY_WIDTH, ROW_WIDTH, REGRET_WIDTH];
const NAMES: [&str; 3] = ["history-0000.bin", "rows-0000.bin", "regrets-0000.bin"];
const LABELS: [&str; 3] = ["history", "rows", "regrets"];

pub(crate) fn baseline_persistence() -> bool {
    std::env::var("RINNEGAN_M11_5_BASELINE_PERSISTENCE").as_deref() == Ok("1")
}

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("checkpoint I/O: {0}")]
    Io(#[from] io::Error),
    #[error("invalid checkpoint: {0}")]
    Invalid(&'static str),
    #[error("incompatible checkpoint: {0}")]
    Incompatible(&'static str),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("checkpoint manifest JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("checkpoint recovery failed: {0}")]
    Recovery(String),
    #[error("checkpoint disk floor: required {required}, available {available}")]
    DiskFloor { required: u64, available: u64 },
    #[error("controlled checkpoint interruption at {boundary}")]
    Interrupted { boundary: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParentIdentity {
    pub generation: u64,
    pub manifest_digest: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub generation: u64,
    pub kind: u16,
    pub shard: u32,
    pub width: u32,
    pub count: u64,
    pub payload_bytes: u64,
}

impl Header {
    pub fn encode(self) -> [u8; HEADER_BYTES] {
        let mut bytes = [0; HEADER_BYTES];
        bytes[..8].copy_from_slice(&MAGIC);
        bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
        bytes[12..14].copy_from_slice(&self.kind.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.generation.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.shard.to_le_bytes());
        bytes[28..32].copy_from_slice(&self.width.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.count.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.payload_bytes.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: [u8; HEADER_BYTES]) -> Result<Self, CodecError> {
        if bytes[..8] != MAGIC {
            return Err(CodecError::Invalid("resident segment magic"));
        }
        if bytes[8..12] != [1, 0, 0, 0] {
            return Err(CodecError::Invalid("unsupported segment version"));
        }
        if bytes[14..16] != [0, 0] || bytes[48..].iter().any(|&byte| byte != 0) {
            return Err(CodecError::Invalid("segment flags or reserved bytes"));
        }
        let header = Self {
            kind: u16::from_le_bytes([bytes[12], bytes[13]]),
            generation: u64_at(&bytes, 16),
            shard: u32_at(&bytes, 24),
            width: u32_at(&bytes, 28),
            count: u64_at(&bytes, 32),
            payload_bytes: u64_at(&bytes, 40),
        };
        let index = header
            .kind
            .checked_sub(1)
            .map(usize::from)
            .filter(|&index| index < WIDTHS.len())
            .ok_or(CodecError::Invalid("segment kind"))?;
        if header.generation == 0
            || header.shard != 0
            || header.width != WIDTHS[index] as u32
            || header.count.checked_mul(u64::from(header.width)) != Some(header.payload_bytes)
            || header
                .payload_bytes
                .checked_add(HEADER_BYTES as u64)
                .is_none()
        {
            return Err(CodecError::Invalid("segment header geometry"));
        }
        Ok(header)
    }
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    let mut field = [0; 8];
    field.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(field)
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    let mut field = [0; 4];
    field.copy_from_slice(&bytes[offset..offset + 4]);
    u32::from_le_bytes(field)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Segment {
    pub name: String,
    pub kind: u16,
    pub shard: u32,
    pub width: u32,
    pub count: u64,
    pub payload_bytes: u64,
    pub file_bytes: u64,
    pub checksum: String,
}

impl Segment {
    fn header(&self, generation: u64) -> Header {
        Header {
            generation,
            kind: self.kind,
            shard: self.shard,
            width: self.width,
            count: self.count,
            payload_bytes: self.payload_bytes,
        }
    }

    fn new(index: usize, count: usize) -> Result<Self, CodecError> {
        let width = WIDTHS[index] as u32;
        let count = u64::try_from(count).map_err(|_| CodecError::Invalid("segment count"))?;
        let payload_bytes = count
            .checked_mul(u64::from(width))
            .ok_or(CodecError::Invalid("segment length overflow"))?;
        Ok(Self {
            name: NAMES[index].to_owned(),
            kind: index as u16 + 1,
            shard: 0,
            width,
            count,
            payload_bytes,
            file_bytes: payload_bytes
                .checked_add(HEADER_BYTES as u64)
                .ok_or(CodecError::Invalid("segment file length overflow"))?,
            checksum: String::new(),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub major: u16,
    pub minor: u16,
    pub byte_order: String,
    pub validation: String,
    pub generation: u64,
    pub parent: Option<ParentIdentity>,
    pub namespace: Namespace,
    pub namespace_digest: String,
    pub limits: ResidentLimits,
    pub store_generation: u64,
    pub next_pass: u64,
    pub logical_digest: String,
    pub physical_digest: String,
    pub trainer: serde_json::Value,
    pub segments: [Segment; 3],
}

fn digest_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl Manifest {
    pub fn validate(&self) -> Result<(), CodecError> {
        if self.format != "resident-checkpoint-v1"
            || self.major != 1
            || self.minor != 0
            || self.byte_order != "little-endian"
            || self.validation != "sealed"
            || self.generation == 0
        {
            return Err(CodecError::Invalid("manifest format or version"));
        }
        if (self.generation == 1) != self.parent.is_none() {
            return Err(CodecError::Invalid("manifest generation requires parent"));
        }
        if let Some(parent) = &self.parent
            && (parent.generation == 0
                || parent.generation >= self.generation
                || !digest_valid(&parent.manifest_digest))
        {
            return Err(CodecError::Invalid("manifest parent identity"));
        }
        if self.namespace_digest
            != blake3::Hash::from_bytes(self.namespace.digest())
                .to_hex()
                .as_str()
            || !digest_valid(&self.logical_digest)
            || !digest_valid(&self.physical_digest)
        {
            return Err(CodecError::Invalid("manifest identity digest"));
        }
        self.limits
            .validate()
            .map_err(|_| CodecError::Invalid("manifest capacity geometry"))?;
        let mut aggregate = 0u64;
        for (index, segment) in self.segments.iter().enumerate() {
            if segment.name != NAMES[index]
                || segment.kind != index as u16 + 1
                || !digest_valid(&segment.checksum)
            {
                return Err(CodecError::Invalid("segment name, kind or checksum"));
            }
            Header::decode(segment.header(self.generation).encode())?;
            if segment.payload_bytes.checked_add(HEADER_BYTES as u64) != Some(segment.file_bytes) {
                return Err(CodecError::Invalid("manifest segment file length"));
            }
            aggregate = aggregate
                .checked_add(segment.file_bytes)
                .ok_or(CodecError::Invalid("aggregate segment length overflow"))?;
        }
        let [history, rows, regrets] = &self.segments;
        let row_max = self
            .limits
            .shard_count
            .checked_mul(((self.limits.slots_per_shard as u128 * 8) / 10) as usize)
            .ok_or(CodecError::Invalid("row capacity overflow"))?;
        if history.count == 0
            || history.count > self.limits.prefix_nodes as u64
            || history.count - 1 > self.limits.prefix_slots as u64
            || rows.count > row_max as u64
            || regrets.count > self.limits.payload_slots as u64
            || rows
                .count
                .checked_mul(2)
                .is_none_or(|minimum| minimum > regrets.count)
            || rows
                .count
                .checked_mul(MAX_WIDTH as u64)
                .is_none_or(|maximum| maximum < regrets.count)
        {
            return Err(CodecError::Invalid(
                "declared counts exceed resident limits",
            ));
        }
        Ok(())
    }
}

pub(crate) use crate::checkpoint_path::PinnedDirectory;

/// Time actual buffered-file writes, amortizing clocks over 64 KiB buffers.
struct TimedFile {
    file: File,
    io_nanos: u64,
}

impl Write for TimedFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let started = Instant::now();
        let result = self.file.write(bytes);
        self.io_nanos = self.io_nanos.saturating_add(elapsed_nanos(started));
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        let started = Instant::now();
        let result = self.file.flush();
        self.io_nanos = self.io_nanos.saturating_add(elapsed_nanos(started));
        result
    }
}

fn elapsed_nanos(started: Instant) -> u64 {
    started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}

#[derive(Default)]
pub(crate) struct SegmentWriteTimings {
    pub(crate) io_nanos: u64,
    pub(crate) offset_order_nanos: u64,
    pub(crate) offset_windows: u64,
}

struct SegmentWriter {
    writer: BufWriter<TimedFile>,
    hash: blake3::Hasher,
    written: u64,
}

impl SegmentWriter {
    fn bytes(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        self.writer.write_all(bytes)?;
        self.hash.update(bytes);
        self.written = self
            .written
            .checked_add(bytes.len() as u64)
            .ok_or(CodecError::Invalid("written length overflow"))?;
        Ok(())
    }
}

struct SegmentReader {
    reader: BufReader<File>,
    hash: blake3::Hasher,
    remaining: u64,
}

impl SegmentReader {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], CodecError> {
        let mut bytes = [0; N];
        self.read(&mut bytes)?;
        Ok(bytes)
    }

    fn read(&mut self, bytes: &mut [u8]) -> Result<(), CodecError> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len() as u64)
            .ok_or(CodecError::Invalid("segment payload overread"))?;
        self.reader.read_exact(bytes)?;
        self.hash.update(bytes);
        Ok(())
    }
}

fn write_segment(
    dir: &PinnedDirectory,
    segment: &mut Segment,
    generation: u64,
    index: usize,
    boundary: &mut impl FnMut(&str) -> Result<(), CodecError>,
    write: impl FnOnce(&mut SegmentWriter) -> Result<(), CodecError>,
) -> Result<u64, CodecError> {
    boundary(&format!("before-{}-write", LABELS[index]))?;
    let file = dir.create_file(OsStr::new(&segment.name))?;
    let mut writer = SegmentWriter {
        writer: BufWriter::with_capacity(BUFFER_BYTES, TimedFile { file, io_nanos: 0 }),
        hash: blake3::Hasher::new(),
        written: 0,
    };
    writer.bytes(&segment.header(generation).encode())?;
    boundary(&format!("after-{}-header", LABELS[index]))?;
    write(&mut writer)?;
    boundary(&format!("after-{}-write", LABELS[index]))?;
    if writer.written != segment.file_bytes {
        return Err(CodecError::Invalid("written segment extent"));
    }
    writer.writer.flush()?;
    boundary(&format!("before-{}-sync", LABELS[index]))?;
    writer.writer.get_ref().file.sync_all()?;
    boundary(&format!("after-{}-sync", LABELS[index]))?;
    boundary(&format!("before-{}-close", LABELS[index]))?;
    let file = writer
        .writer
        .into_inner()
        .map_err(|error| error.into_error())?;
    segment.checksum = writer.hash.finalize().to_hex().to_string();
    Ok(file.io_nanos)
}

fn read_segment<T>(
    dir: &PinnedDirectory,
    segment: &Segment,
    generation: u64,
    read: impl FnOnce(&mut SegmentReader) -> Result<T, CodecError>,
) -> Result<T, CodecError> {
    let file = dir.open_file(OsStr::new(&segment.name))?;
    if file.metadata()?.len() != segment.file_bytes {
        return Err(CodecError::Invalid("actual segment length"));
    }
    let mut reader = SegmentReader {
        reader: BufReader::with_capacity(BUFFER_BYTES, file),
        hash: blake3::Hasher::new(),
        remaining: segment.file_bytes,
    };
    let header = Header::decode(reader.bytes()?)?;
    if header != segment.header(generation) {
        return Err(CodecError::Invalid("segment header differs from manifest"));
    }
    let value = read(&mut reader)?;
    let mut extra = [0; 1];
    if reader.remaining != 0
        || reader.reader.read(&mut extra)? != 0
        || reader.hash.finalize().to_hex().as_str() != segment.checksum
    {
        return Err(CodecError::Invalid("segment extent or checksum"));
    }
    Ok(value)
}

fn segments_for(store: &ResidentStore) -> Result<[Segment; 3], CodecError> {
    Ok([
        Segment::new(0, store.prefix_count())?,
        Segment::new(1, store.row_count())?,
        Segment::new(2, store.payload_slots())?,
    ])
}

pub fn forecast_bytes(store: &ResidentStore) -> Result<u64, CodecError> {
    segments_for(store)?
        .iter()
        .try_fold(MANIFEST_MAX_BYTES as u64, |total, segment| {
            total
                .checked_add(segment.file_bytes)
                .ok_or(CodecError::Invalid("checkpoint forecast overflow"))
        })
}

pub fn segment_scratch_bound(store: &ResidentStore) -> Result<usize, CodecError> {
    let available = store.limits.ledger.merge;
    let row_bytes = product(store.row_count(), size_of::<usize>())?;
    let useful = if row_bytes <= available {
        row_bytes
    } else {
        product(store.payload_slots(), size_of::<usize>())?
    };
    let bound = useful.min(available) / size_of::<usize>() * size_of::<usize>();
    if store.row_count() != 0 {
        check("merge", size_of::<usize>(), bound)?;
    }
    Ok(bound)
}

/// Enumerate original insertion order with bounded windows over payload offsets.
/// Each window records only starting offsets; no row copies or sort-run files.
fn visit_offset_order(
    store: &ResidentStore,
    timings: &mut SegmentWriteTimings,
    mut visit: impl FnMut(usize, IndexSlot) -> Result<(), CodecError>,
) -> Result<(), CodecError> {
    let started = Instant::now();
    let capacity = segment_scratch_bound(store)? / size_of::<usize>();
    if store.used == 0 {
        return if store.rows == 0 {
            Ok(())
        } else {
            Err(CodecError::Invalid("empty extent with rows"))
        };
    }
    let mut offsets = Vec::new();
    offsets
        .try_reserve_exact(capacity)
        .map_err(|_| StoreError::Allocation)?;
    check(
        "merge",
        product(offsets.capacity(), size_of::<usize>())?,
        store.limits.ledger.merge,
    )?;
    // Usually a compact row-reference sort fits, saving scratch proportional to
    // action width. Large stores use the offset windows below to bound memory
    // and avoid temporary disk writes.
    if capacity >= store.rows {
        for (flat, entry) in store.index.slots().iter().enumerate() {
            if entry.key != 0 {
                if offsets.len() == capacity {
                    return Err(CodecError::Invalid("resident row count"));
                }
                offsets.push(flat);
            }
        }
        offsets.sort_unstable_by_key(|&flat| {
            store.index.slots()[flat].descriptor & ((1u64 << 48) - 1)
        });
        timings.offset_order_nanos += elapsed_nanos(started);
        let mut cursor = 0;
        for &flat in &offsets {
            let entry = store.index.slots()[flat];
            let desc = Descriptor::decode(entry.descriptor)?;
            if desc.offset() != cursor {
                return Err(CodecError::Invalid("noncontiguous resident spans"));
            }
            cursor = desc.span(store.used)?.end;
            visit(flat, entry)?;
        }
        if offsets.len() != store.rows || cursor != store.used {
            return Err(CodecError::Invalid("resident extent or row count"));
        }
        return Ok(());
    }
    offsets.resize(capacity, usize::MAX);
    timings.offset_order_nanos += elapsed_nanos(started);
    let mut start = 0;
    let mut cursor = 0;
    let mut rows = 0;
    while start < store.used {
        let started = Instant::now();
        let end = start.saturating_add(capacity).min(store.used);
        offsets[..end - start].fill(usize::MAX);
        for (flat, entry) in store.index.slots().iter().enumerate() {
            if entry.key == 0 {
                continue;
            }
            let desc = Descriptor::decode(entry.descriptor)?;
            if (start..end).contains(&desc.offset()) {
                let cell = &mut offsets[desc.offset() - start];
                if *cell != usize::MAX {
                    return Err(CodecError::Invalid("duplicate resident span start"));
                }
                *cell = flat;
            }
        }
        timings.offset_order_nanos += elapsed_nanos(started);
        timings.offset_windows += 1;
        for &flat in &offsets[..end - start] {
            if flat == usize::MAX {
                continue;
            }
            let entry = store.index.slots()[flat];
            let desc = Descriptor::decode(entry.descriptor)?;
            if desc.offset() != cursor {
                return Err(CodecError::Invalid("noncontiguous resident spans"));
            }
            cursor = desc.span(store.used)?.end;
            visit(flat, entry)?;
            rows += 1;
        }
        start = end;
    }
    if rows != store.rows || cursor != store.used {
        return Err(CodecError::Invalid("resident extent or row count"));
    }
    Ok(())
}

fn prefix_record(id: u64, node: &PrefixNode) -> [u8; HISTORY_WIDTH] {
    let mut bytes = [0; HISTORY_WIDTH];
    bytes[..8].copy_from_slice(&id.to_le_bytes());
    bytes[8..16].copy_from_slice(&node.parent.to_le_bytes());
    bytes[16..].copy_from_slice(&node.edge.to_bytes());
    bytes
}

fn read_prefix(bytes: [u8; HISTORY_WIDTH]) -> Result<(u64, PrefixNode), CodecError> {
    let edge = match bytes[16] {
        0 => Edge::Action(bytes[17]),
        1 => Edge::Street(bytes[17]),
        _ => return Err(CodecError::Invalid("prefix edge tag")),
    };
    Ok((
        u64_at(&bytes, 0),
        PrefixNode {
            parent: u64_at(&bytes, 8),
            edge,
        },
    ))
}

fn row_record(entry: IndexSlot, actions: &[ActionToken]) -> [u8; ROW_WIDTH] {
    let mut bytes = [0; ROW_WIDTH];
    bytes[..8].copy_from_slice(&entry.key.to_le_bytes());
    bytes[8..16].copy_from_slice(&entry.descriptor.to_le_bytes());
    for (index, token) in actions.iter().enumerate() {
        let offset = 16 + index * 9;
        bytes[offset] = token.tag;
        bytes[offset + 1..offset + 9].copy_from_slice(&token.total.to_le_bytes());
    }
    bytes
}

fn read_row(
    bytes: [u8; ROW_WIDTH],
    namespace: Namespace,
) -> Result<(PackedKey, Descriptor, [ActionToken; MAX_WIDTH]), CodecError> {
    let key = PackedKey::decode(u64_at(&bytes, 0), namespace.buckets)
        .map_err(|_| CodecError::Invalid("row packed key"))?;
    let desc =
        Descriptor::decode(u64_at(&bytes, 8)).map_err(|_| CodecError::Invalid("row descriptor"))?;
    let mut actions = [ActionToken::default(); MAX_WIDTH];
    for (index, token) in actions.iter_mut().enumerate() {
        let offset = 16 + index * 9;
        *token = ActionToken {
            tag: bytes[offset],
            total: u64_at(&bytes, offset + 1),
        };
    }
    if actions[desc.width()..]
        .iter()
        .any(|token| *token != ActionToken::default())
    {
        return Err(CodecError::Invalid("nonzero unused action fields"));
    }
    ActionToken::validate(&actions[..desc.width()])
        .map_err(|_| CodecError::Invalid("row action layout"))?;
    Ok((key, desc, actions))
}

fn admitted_scratch(store: &ResidentStore) -> Result<(), CodecError> {
    check(
        "other",
        add(store.allocated().other, CODEC_OTHER_SCRATCH_BYTES)?,
        store.limits.ledger.other,
    )?;
    if store.preparation.load(Ordering::Acquire) {
        return Err(StoreError::Stale.into());
    }
    Ok(())
}

pub fn write_segments(
    dir: &Path,
    store: &ResidentStore,
    generation: u64,
    parent: Option<ParentIdentity>,
    trainer: serde_json::Value,
    logical_digest: String,
    boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<Manifest, CodecError> {
    let dir = PinnedDirectory::open(dir)?;
    write_segments_in(
        &dir,
        store,
        generation,
        parent,
        trainer,
        logical_digest,
        boundary,
    )
    .map(|(manifest, _)| manifest)
}

pub(crate) fn write_segments_in(
    dir: &PinnedDirectory,
    store: &ResidentStore,
    generation: u64,
    parent: Option<ParentIdentity>,
    trainer: serde_json::Value,
    logical_digest: String,
    mut boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<(Manifest, SegmentWriteTimings), CodecError> {
    admitted_scratch(store)?;
    let mut segments = segments_for(store)?;
    let mut timings = SegmentWriteTimings::default();
    let history_io = write_segment(
        dir,
        &mut segments[0],
        generation,
        0,
        &mut boundary,
        |writer| {
            for (index, node) in store.prefixes.nodes().iter().enumerate() {
                writer.bytes(&prefix_record(index as u64 + 1, node))?;
            }
            Ok(())
        },
    )?;
    let rows_io = write_segment(
        dir,
        &mut segments[1],
        generation,
        1,
        &mut boundary,
        |writer| {
            visit_offset_order(store, &mut timings, |flat, entry| {
                writer.bytes(&row_record(
                    entry,
                    &store.layout_at(flat, Descriptor::decode(entry.descriptor)?)?,
                ))
            })
        },
    )?;
    let regrets_io = write_segment(
        dir,
        &mut segments[2],
        generation,
        2,
        &mut boundary,
        |writer| {
            if baseline_persistence() {
                for &regret in &store.payload[..store.used] {
                    if !regret.is_finite() {
                        return Err(StoreError::Numeric("resident regret").into());
                    }
                    writer.bytes(&regret.to_bits().to_le_bytes())?;
                }
            } else {
                let mut buffer = [0; BUFFER_BYTES];
                for values in store.payload[..store.used].chunks(BUFFER_BYTES / REGRET_WIDTH) {
                    let bytes = &mut buffer[..values.len() * REGRET_WIDTH];
                    for (&value, output) in
                        values.iter().zip(bytes.as_chunks_mut::<REGRET_WIDTH>().0)
                    {
                        if !value.is_finite() {
                            return Err(StoreError::Numeric("resident regret").into());
                        }
                        output.copy_from_slice(&value.to_bits().to_le_bytes());
                    }
                    writer.bytes(bytes)?;
                }
            }
            Ok(())
        },
    )?;
    let manifest = Manifest {
        format: "resident-checkpoint-v1".to_owned(),
        major: 1,
        minor: 0,
        byte_order: "little-endian".to_owned(),
        validation: "sealed".to_owned(),
        generation,
        parent,
        namespace: store.namespace,
        namespace_digest: blake3::Hash::from_bytes(store.namespace.digest())
            .to_hex()
            .to_string(),
        limits: store.limits,
        store_generation: store.generation,
        next_pass: store.next_pass,
        logical_digest,
        physical_digest: store.physical_digest(),
        trainer,
        segments,
    };
    manifest.validate()?;
    timings.io_nanos = history_io
        .saturating_add(rows_io)
        .saturating_add(regrets_io);
    Ok((manifest, timings))
}

struct ManifestBytes(Vec<u8>);
impl Write for ManifestBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MANIFEST_MAX_BYTES - self.0.len() {
            return Err(io::Error::other("manifest exceeds byte limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn write_manifest(
    dir: &Path,
    manifest: &Manifest,
    boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<String, CodecError> {
    let dir = PinnedDirectory::open(dir)?;
    write_manifest_in(&dir, manifest, boundary)
}

pub(crate) fn write_manifest_in(
    dir: &PinnedDirectory,
    manifest: &Manifest,
    mut boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<String, CodecError> {
    manifest.validate()?;
    let mut bytes = ManifestBytes(Vec::new());
    bytes
        .0
        .try_reserve_exact(MANIFEST_MAX_BYTES)
        .map_err(|_| StoreError::Allocation)?;
    serde_json::to_writer(&mut bytes, manifest)?;
    bytes.write_all(b"\n")?;
    let digest = blake3::hash(&bytes.0).to_hex().to_string();
    boundary("before-manifest-write")?;
    let mut file = dir.create_file(OsStr::new("manifest.json"))?;
    file.write_all(&bytes.0)?;
    boundary("after-manifest-write")?;
    file.flush()?;
    boundary("before-manifest-sync")?;
    file.sync_all()?;
    boundary("after-manifest-sync")?;
    boundary("before-manifest-close")?;
    drop(file);
    Ok(digest)
}

pub fn read_manifest(dir: &Path) -> Result<(Manifest, String), CodecError> {
    read_manifest_in(&PinnedDirectory::open(dir)?)
}

pub(crate) fn read_manifest_in(dir: &PinnedDirectory) -> Result<(Manifest, String), CodecError> {
    let file = dir.open_file(OsStr::new("manifest.json"))?;
    let len = file.metadata()?.len();
    if len == 0 || len > MANIFEST_MAX_BYTES as u64 {
        return Err(CodecError::Invalid("manifest length"));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(MANIFEST_MAX_BYTES + 1)
        .map_err(|_| StoreError::Allocation)?;
    file.take(MANIFEST_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != len {
        return Err(CodecError::Invalid("manifest length changed"));
    }
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    manifest.validate()?;
    Ok((manifest, blake3::hash(&bytes).to_hex().to_string()))
}

pub fn verify_integrity(dir: &Path, manifest: &Manifest) -> Result<(), CodecError> {
    verify_integrity_in(&PinnedDirectory::open(dir)?, manifest)
}

pub(crate) fn verify_integrity_in(
    dir: &PinnedDirectory,
    manifest: &Manifest,
) -> Result<(), CodecError> {
    manifest.validate()?;
    let mut buffer = [0; BUFFER_BYTES];
    for segment in &manifest.segments {
        read_segment(dir, segment, manifest.generation, |reader| {
            while reader.remaining > 0 {
                let len = reader.remaining.min(BUFFER_BYTES as u64) as usize;
                reader.read(&mut buffer[..len])?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

pub fn verify_segments(
    dir: &Path,
    manifest: &Manifest,
    store: &ResidentStore,
) -> Result<(), CodecError> {
    verify_segments_in(&PinnedDirectory::open(dir)?, manifest, store)
}

pub(crate) fn verify_segments_in(
    dir: &PinnedDirectory,
    manifest: &Manifest,
    store: &ResidentStore,
) -> Result<(), CodecError> {
    verify_segments_with_digest_in(dir, manifest, store, None)
}

/// The supplied digest may only come from writing this very same borrowed
/// store. Reader verification still checks every segment and its checksum.
pub(crate) fn verify_segments_with_digest_in(
    dir: &PinnedDirectory,
    manifest: &Manifest,
    store: &ResidentStore,
    written_digest: Option<&str>,
) -> Result<(), CodecError> {
    admitted_scratch(store)?;
    manifest.validate()?;
    let computed_digest;
    let digest = match written_digest {
        Some(digest) => digest,
        None => {
            computed_digest = store.physical_digest();
            &computed_digest
        }
    };
    if manifest.namespace != store.namespace
        || manifest.limits != store.limits
        || manifest.store_generation != store.generation
        || manifest.next_pass != store.next_pass
        || manifest.physical_digest != digest
    {
        return Err(CodecError::Invalid("manifest differs from frozen store"));
    }
    let expected = segments_for(store)?;
    for (expected, actual) in expected.iter().zip(&manifest.segments) {
        if expected.count != actual.count {
            return Err(CodecError::Invalid(
                "segment count differs from frozen store",
            ));
        }
    }
    read_segment(dir, &manifest.segments[0], manifest.generation, |reader| {
        for (index, node) in store.prefixes.nodes().iter().enumerate() {
            if reader.bytes::<HISTORY_WIDTH>()? != prefix_record(index as u64 + 1, node) {
                return Err(CodecError::Invalid("prefix differs from frozen store"));
            }
        }
        Ok(())
    })?;
    read_segment(dir, &manifest.segments[1], manifest.generation, |reader| {
        if written_digest.is_none() {
            return visit_offset_order(
                store,
                &mut SegmentWriteTimings::default(),
                |flat, entry| {
                    if reader.bytes::<ROW_WIDTH>()?
                        != row_record(
                            entry,
                            &store.layout_at(flat, Descriptor::decode(entry.descriptor)?)?,
                        )
                    {
                        return Err(CodecError::Invalid("row differs from frozen store"));
                    }
                    Ok(())
                },
            );
        }
        // Read rows independently, in their required contiguous payload order.
        // Each exact key must resolve to the original descriptor and action
        // layout. Positive nonoverlapping extents exclude duplicate rows.
        let mut cursor = 0;
        for _ in 0..store.rows {
            let bytes = reader.bytes::<ROW_WIDTH>()?;
            let (key, desc, _) = read_row(bytes, store.namespace)?;
            if desc.offset() != cursor {
                return Err(CodecError::Invalid("noncontiguous resident spans"));
            }
            cursor = desc.span(store.used)?.end;
            let probe = store.index.probe(key, &[]);
            let ProbeOutcome::Hit { slot, descriptor } = probe.outcome else {
                return Err(CodecError::Invalid("row differs from frozen store"));
            };
            let flat = store.flat_slot(probe.shard, slot);
            let entry = store.index.slots()[flat];
            if descriptor != desc.raw() || bytes != row_record(entry, &store.layout_at(flat, desc)?)
            {
                return Err(CodecError::Invalid("row differs from frozen store"));
            }
        }
        if cursor != store.used {
            return Err(CodecError::Invalid("resident extent or row count"));
        }
        Ok(())
    })?;
    read_segment(dir, &manifest.segments[2], manifest.generation, |reader| {
        if written_digest.is_none() {
            for &value in &store.payload[..store.used] {
                if reader.bytes::<REGRET_WIDTH>()? != value.to_bits().to_le_bytes() {
                    return Err(CodecError::Invalid("regret differs from frozen store"));
                }
            }
        } else {
            let mut buffer = [0; BUFFER_BYTES];
            for values in store.payload[..store.used].chunks(BUFFER_BYTES / REGRET_WIDTH) {
                let bytes = &mut buffer[..values.len() * REGRET_WIDTH];
                reader.read(bytes)?;
                for (&value, input) in values.iter().zip(bytes.as_chunks::<REGRET_WIDTH>().0) {
                    if *input != value.to_bits().to_le_bytes() {
                        return Err(CodecError::Invalid("regret differs from frozen store"));
                    }
                }
            }
        }
        Ok(())
    })
}

pub fn restore_segments(
    dir: &Path,
    manifest: &Manifest,
    expected_namespace: Namespace,
    limits: ResidentLimits,
) -> Result<ResidentStore, CodecError> {
    restore_segments_in(
        &PinnedDirectory::open(dir)?,
        manifest,
        expected_namespace,
        limits,
    )
}

pub(crate) fn restore_segments_in(
    dir: &PinnedDirectory,
    manifest: &Manifest,
    expected_namespace: Namespace,
    limits: ResidentLimits,
) -> Result<ResidentStore, CodecError> {
    manifest.validate()?;
    if manifest.namespace != expected_namespace {
        return Err(CodecError::Incompatible("resident namespace"));
    }
    if manifest.limits != limits {
        return Err(CodecError::Incompatible("resident capacities"));
    }
    // A forged claim cannot increase allocation ceilings beyond the requested limits.
    check(
        "other",
        add(
            ResidentStore::other_metadata_bytes(),
            CODEC_OTHER_SCRATCH_BYTES,
        )?,
        limits.ledger.other,
    )?;
    // Check framing for every segment before reserving final slabs. The
    // requested, already matched capacities are the allocation ceiling.
    // Verify full checksums while filling those slabs in one streaming pass.
    for segment in &manifest.segments {
        let mut file = dir.open_file(OsStr::new(&segment.name))?;
        let mut header = [0; HEADER_BYTES];
        if file.metadata()?.len() != segment.file_bytes {
            return Err(CodecError::Invalid("actual segment length"));
        }
        file.read_exact(&mut header)?;
        if Header::decode(header)? != segment.header(manifest.generation) {
            return Err(CodecError::Invalid("segment header differs from manifest"));
        }
    }
    let mut store = ResidentStore::new(expected_namespace, limits)?;
    read_segment(dir, &manifest.segments[0], manifest.generation, |reader| {
        for expected in 1..=manifest.segments[0].count {
            let (id, node) = read_prefix(reader.bytes()?)?;
            if id != expected {
                return Err(CodecError::Invalid("nonconsecutive prefix ids"));
            }
            store
                .prefixes
                .restore_node(id, node)
                .map_err(|_| CodecError::Invalid("prefix topology or duplicate tuple"))?;
        }
        Ok(())
    })?;
    let extent = usize::try_from(manifest.segments[2].count)
        .map_err(|_| CodecError::Invalid("payload count overflow"))?;
    store.restore_layouts(extent)?;
    read_segment(dir, &manifest.segments[1], manifest.generation, |reader| {
        let mut cursor = 0;
        let mut path = [Edge::Action(0); 244];
        for _ in 0..manifest.segments[1].count {
            let (key, desc, actions) = read_row(reader.bytes()?, expected_namespace)?;
            if desc.offset() != cursor {
                return Err(CodecError::Invalid("nonmonotone or overlapping span"));
            }
            cursor = desc
                .span(extent)
                .map_err(|_| CodecError::Invalid("span exceeds payload extent"))?
                .end;
            let path = store
                .prefixes
                .expand_into(key.history(), &mut path)
                .map_err(|_| CodecError::Invalid("row references invalid prefix"))?;
            let street = path
                .iter()
                .rev()
                .find_map(|edge| match edge {
                    Edge::Street(street) => Some(*street),
                    _ => None,
                })
                .unwrap_or(0);
            if street != key.street() {
                return Err(CodecError::Invalid("row street differs from prefix"));
            }
            let probe = store.index.probe(key, &[]);
            let ProbeOutcome::Vacant { slot } = probe.outcome else {
                return Err(CodecError::Invalid("duplicate row or exhausted index"));
            };
            store
                .index
                .check_insert(probe.shard, &[])
                .map_err(|_| CodecError::Invalid("row exceeds shard load ceiling"))?;
            let flat = store.flat_slot(probe.shard, slot);
            store.restore_layout(flat, desc, &actions[..desc.width()])?;
            store.index.publish(Placement {
                shard: probe.shard,
                slot,
                entry: IndexSlot {
                    key: key.raw(),
                    descriptor: desc.raw(),
                },
            });
            store.rows += 1;
        }
        if cursor != extent {
            return Err(CodecError::Invalid("payload extent differs from row spans"));
        }
        Ok(())
    })?;
    read_segment(dir, &manifest.segments[2], manifest.generation, |reader| {
        if baseline_persistence() {
            for value in &mut store.payload[..extent] {
                *value = f64::from_bits(u64::from_le_bytes(reader.bytes()?));
                if !value.is_finite() {
                    return Err(CodecError::Invalid("nonfinite regret"));
                }
            }
        } else {
            let mut buffer = [0; BUFFER_BYTES];
            for values in store.payload[..extent].chunks_mut(BUFFER_BYTES / REGRET_WIDTH) {
                let bytes = &mut buffer[..values.len() * REGRET_WIDTH];
                reader.read(bytes)?;
                for (value, input) in values.iter_mut().zip(bytes.as_chunks::<REGRET_WIDTH>().0) {
                    *value = f64::from_bits(u64::from_le_bytes(*input));
                    if !value.is_finite() {
                        return Err(CodecError::Invalid("nonfinite regret"));
                    }
                }
            }
        }
        Ok(())
    })?;
    store.used = extent;
    store.generation = manifest.store_generation;
    store.next_pass = manifest.next_pass;
    if store.physical_digest() != manifest.physical_digest {
        return Err(CodecError::Invalid("reconstructed physical digest"));
    }
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LogicalKey, LogicalRow};

    #[test]
    fn golden_header() {
        let header = Header {
            generation: 0x0807_0605_0403_0201,
            kind: 3,
            shard: 0,
            width: 8,
            count: 2,
            payload_bytes: 16,
        };
        let golden = [
            82, 73, 78, 82, 69, 83, 48, 49, 1, 0, 0, 0, 3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0, 0,
            0, 0, 8, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(header.encode(), golden);
        assert_eq!(Header::decode(golden).unwrap(), header);
        for offset in [0, 8, 10, 12, 14, 24, 28, 32, 40, 48, 63] {
            let mut damaged = golden;
            damaged[offset] ^= 0x80;
            assert!(Header::decode(damaged).is_err(), "offset {offset}");
        }
        let mut overflow = golden;
        overflow[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(Header::decode(overflow).is_err());
    }

    #[test]
    fn native_round_trip_preserves_physical_and_canonical_order() {
        let namespace = Namespace {
            rules: [1; 32],
            menu: [2; 32],
            artifact: [3; 32],
            buckets: [169, 4, 4, 4],
        };
        let limits = ResidentLimits::default();
        let actions = vec![
            ActionToken { tag: 0, total: 0 },
            ActionToken { tag: 2, total: 0 },
        ];
        let logical_rows: Vec<_> = (0..20u16)
            .map(|bucket| LogicalRow {
                key: LogicalKey {
                    path: vec![Edge::Action((bucket % 5) as u8)],
                    actor: 2,
                    street: 0,
                    bucket,
                },
                actions: actions.clone(),
                regrets: vec![-0.0, f64::from(bucket) * -0.5],
            })
            .collect();
        let store = ResidentStore::import(namespace, limits, &logical_rows, 48, 48).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let manifest = write_segments(
            dir.path(),
            &store,
            1,
            None,
            serde_json::Value::Null,
            "0".repeat(64),
            |_| Ok(()),
        )
        .unwrap();
        let digest = write_manifest(dir.path(), &manifest, |_| Ok(())).unwrap();
        let (manifest, reopened_digest) = read_manifest(dir.path()).unwrap();
        assert_eq!(digest, reopened_digest);
        verify_segments(dir.path(), &manifest, &store).unwrap();
        let pinned = PinnedDirectory::open(dir.path()).unwrap();
        let verify_written = |manifest: &Manifest| {
            verify_segments_with_digest_in(
                &pinned,
                manifest,
                &store,
                Some(&manifest.physical_digest),
            )
        };
        verify_written(&manifest).unwrap();

        // The independent readback must reject altered rows or regret bits
        // even if the altered segment checksum itself is internally consistent.
        for (index, offset) in [(1, HEADER_BYTES + 16), (2, HEADER_BYTES + 7)] {
            let path = dir.path().join(&manifest.segments[index].name);
            let original = std::fs::read(&path).unwrap();
            let mut damaged = original.clone();
            damaged[offset] ^= 0x01;
            let mut forged = manifest.clone();
            forged.segments[index].checksum = blake3::hash(&damaged).to_hex().to_string();
            std::fs::write(&path, damaged).unwrap();
            assert!(verify_written(&forged).is_err());
            std::fs::write(&path, original).unwrap();
        }
        verify_written(&manifest).unwrap();
        let restored = restore_segments(dir.path(), &manifest, namespace, limits).unwrap();
        assert_eq!(restored.physical_digest(), store.physical_digest());
        let oracle = store.expand().unwrap();
        let mut count = 0;
        restored
            .visit_canonical::<StoreError>(|path, key, actions, regrets| {
                let expected = &oracle[count];
                assert_eq!(path, expected.key.path);
                assert_eq!(key.actor(), expected.key.actor);
                assert_eq!(key.street(), expected.key.street);
                assert_eq!(key.bucket(), expected.key.bucket);
                assert_eq!(actions, expected.actions);
                assert!(
                    regrets
                        .iter()
                        .zip(&expected.regrets)
                        .all(|(a, b)| a.to_bits() == b.to_bits())
                );
                count += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(count, oracle.len());
        // Force tiny offset windows independently of training allocations.
        let mut windows = restored;
        windows.limits.ledger.merge = 3 * size_of::<usize>();
        let mut seen = 0;
        visit_offset_order(&windows, &mut SegmentWriteTimings::default(), |_, entry| {
            let desc = Descriptor::decode(entry.descriptor)?;
            assert_eq!(desc.offset(), seen);
            seen += desc.width();
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, windows.payload_slots());
    }
}
