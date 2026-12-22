//! Native resident checkpoint framing and bounded streaming reconstruction.
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    mem::size_of,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Instant,
};

use serde::{Deserialize, Serialize};

use crate::compression::{CHUNK_BYTES, FrameDecoder, FrameEncoder, encoded_bound, frames};
pub use crate::compression::{COMPRESSION_SCRATCH_BYTES, CheckpointCodec, CompressionMetadata};

use crate::{
    ActionToken, Descriptor, Edge, INTEGER_QUANTIZER, INTEGER_REDUCTION, INTEGER_ROUNDING,
    Namespace, PackedKey, RegretFormat, RegretView, ResidentLimits, ResidentStore, StoreError,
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
const INTEGER_WIDTH: usize = 4;
const INTEGER_MAGIC: [u8; 8] = *b"RINRES02";
const F32_WIDTH: usize = 4;
const F32_KIND: u16 = 4;
const F32_MAGIC: [u8; 8] = *b"RINRES03";
const DISCOUNT_MAGIC: [u8; 8] = *b"RINRES04";
const DISCOUNT_ROW_KIND: u16 = 5;
const DISCOUNT_ROW_WIDTH: usize = ROW_WIDTH + size_of::<u32>();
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
    #[error(
        "verified checkpoint published at pass {next_pass}, but generation receipt failed: {reason}"
    )]
    GenerationReceipt {
        identity: ParentIdentity,
        next_pass: u64,
        reason: String,
    },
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
        let integer = self.kind == 3 && self.width == INTEGER_WIDTH as u32;
        let (magic, version) = if self.kind == DISCOUNT_ROW_KIND {
            (DISCOUNT_MAGIC, 4u16)
        } else if self.kind == F32_KIND {
            (F32_MAGIC, 3u16)
        } else if integer {
            (INTEGER_MAGIC, 2u16)
        } else {
            (MAGIC, 1u16)
        };
        bytes[..8].copy_from_slice(&magic);
        bytes[8..10].copy_from_slice(&version.to_le_bytes());
        bytes[12..14].copy_from_slice(&self.kind.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.generation.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.shard.to_le_bytes());
        bytes[28..32].copy_from_slice(&self.width.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.count.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.payload_bytes.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: [u8; HEADER_BYTES]) -> Result<Self, CodecError> {
        let version = if bytes[..8] == MAGIC {
            1
        } else if bytes[..8] == INTEGER_MAGIC {
            2
        } else if bytes[..8] == F32_MAGIC {
            3
        } else if bytes[..8] == DISCOUNT_MAGIC {
            4
        } else {
            return Err(CodecError::Invalid("resident segment magic"));
        };
        if bytes[8..12] != [version, 0, 0, 0] {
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
        let width = match (version, header.kind) {
            (1, 1..=3) => WIDTHS[usize::from(header.kind - 1)],
            (2, 3) => INTEGER_WIDTH,
            (3, F32_KIND) => F32_WIDTH,
            (4, DISCOUNT_ROW_KIND) => DISCOUNT_ROW_WIDTH,
            _ => return Err(CodecError::Invalid("segment kind or numeric format")),
        };
        if header.generation == 0
            || header.shard != 0
            || header.width != width as u32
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<CompressionMetadata>,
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

    fn new(index: usize, count: usize, format: RegretFormat) -> Result<Self, CodecError> {
        let width = segment_width(index, format) as u32;
        let count = u64::try_from(count).map_err(|_| CodecError::Invalid("segment count"))?;
        let payload_bytes = count
            .checked_mul(u64::from(width))
            .ok_or(CodecError::Invalid("segment length overflow"))?;
        Ok(Self {
            name: NAMES[index].to_owned(),
            kind: segment_kind(index, format),
            shard: 0,
            width,
            count,
            payload_bytes,
            file_bytes: payload_bytes
                .checked_add(HEADER_BYTES as u64)
                .ok_or(CodecError::Invalid("segment file length overflow"))?,
            checksum: String::new(),
            compression: None,
        })
    }
}

fn segment_width(index: usize, format: RegretFormat) -> usize {
    if index == 2 {
        format.stride()
    } else if index == 1 && format == RegretFormat::DiscountedF64 {
        DISCOUNT_ROW_WIDTH
    } else {
        WIDTHS[index]
    }
}

fn segment_kind(index: usize, format: RegretFormat) -> u16 {
    if index == 1 && format == RegretFormat::DiscountedF64 {
        DISCOUNT_ROW_KIND
    } else if index == 2 && format == RegretFormat::F32 {
        F32_KIND
    } else {
        index as u16 + 1
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegerRegretMetadata {
    pub units_per_chip: u32,
    pub width: u8,
    pub signed: bool,
    pub rounding: String,
    pub quantizer: String,
    pub reduction: String,
}

impl IntegerRegretMetadata {
    fn new(units_per_chip: u32) -> Self {
        Self {
            units_per_chip,
            width: INTEGER_WIDTH as u8,
            signed: true,
            rounding: INTEGER_ROUNDING.to_owned(),
            quantizer: INTEGER_QUANTIZER.to_owned(),
            reduction: INTEGER_REDUCTION.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct F32RegretMetadata {
    pub width: u8,
    pub encoding: String,
    pub rounding: String,
    pub contract: String,
    pub reduction: String,
}

impl F32RegretMetadata {
    fn new() -> Self {
        Self {
            width: F32_WIDTH as u8,
            encoding: "ieee754-binary32".into(),
            rounding: "nearest-ties-even".into(),
            contract: crate::numeric::F32_UPDATE_CONTRACT.into(),
            reduction: INTEGER_REDUCTION.into(),
        }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integer_regrets: Option<IntegerRegretMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub f32_regrets: Option<F32RegretMetadata>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub average_blobs: Vec<AverageBlob>,
}

/// Immutable external averaging contribution. The digest covers all bytes,
/// including its estimator-specific framing and metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AverageBlob {
    pub digest: String,
    pub bytes: u64,
}

pub const AVERAGING_DIRECTORY: &str = "averaging";

impl AverageBlob {
    pub fn path(&self, run: &Path) -> Result<PathBuf, CodecError> {
        Ok(run.join(AVERAGING_DIRECTORY).join(self.file_name()?))
    }

    pub(crate) fn file_name(&self) -> Result<String, CodecError> {
        if self.bytes == 0 || !digest_valid(&self.digest) {
            return Err(CodecError::Invalid("average blob identity"));
        }
        Ok(format!("{}.bin", self.digest))
    }
}

/// Manifest size already bounds the number of serialized references. Apply
/// the same conservative bound before copying a caller-provided list.
pub(crate) fn validate_average_blobs(blobs: &[AverageBlob]) -> Result<u64, CodecError> {
    if blobs.len() > MANIFEST_MAX_BYTES / 80 {
        return Err(CodecError::Invalid("average blob reference count"));
    }
    let mut total = 0u64;
    for (index, blob) in blobs.iter().enumerate() {
        blob.file_name()?;
        if blobs[..index]
            .iter()
            .any(|other| other.digest == blob.digest)
        {
            return Err(CodecError::Invalid("duplicate average blob identity"));
        }
        total = total
            .checked_add(blob.bytes)
            .ok_or(CodecError::Invalid("average blob total bytes overflow"))?;
    }
    Ok(total)
}

pub(crate) fn average_blob_identity(mut file: &File) -> Result<AverageBlob, CodecError> {
    let bytes = file.metadata()?.len();
    if bytes == 0 {
        return Err(CodecError::Invalid("empty average blob"));
    }
    let mut remaining = bytes;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0; BUFFER_BYTES];
    while remaining != 0 {
        let count = remaining.min(BUFFER_BYTES as u64) as usize;
        file.read_exact(&mut buffer[..count])?;
        hasher.update(&buffer[..count]);
        remaining -= count as u64;
    }
    let mut extra = [0; 1];
    if file.read(&mut extra)? != 0 || file.metadata()?.len() != bytes {
        return Err(CodecError::Invalid("average blob extent changed"));
    }
    Ok(AverageBlob {
        digest: hasher.finalize().to_hex().to_string(),
        bytes,
    })
}

pub(crate) fn verify_average_blobs_in(
    run: &PinnedDirectory,
    blobs: &[AverageBlob],
) -> Result<(), CodecError> {
    validate_average_blobs(blobs)?;
    if blobs.is_empty() {
        return Ok(());
    }
    let directory = run.open_child_dir(OsStr::new(AVERAGING_DIRECTORY))?;
    for blob in blobs {
        let file = directory.open_file(OsStr::new(&blob.file_name()?))?;
        if file.metadata()?.len() != blob.bytes || average_blob_identity(&file)? != *blob {
            return Err(CodecError::Invalid("average blob length or digest"));
        }
    }
    Ok(())
}

pub fn verify_average_blobs(run: &Path, blobs: &[AverageBlob]) -> Result<(), CodecError> {
    if blobs.is_empty() {
        return Ok(());
    }
    verify_average_blobs_in(&PinnedDirectory::open(run)?, blobs)
}

fn verify_generation_average_blobs(dir: &Path, manifest: &Manifest) -> Result<(), CodecError> {
    if manifest.average_blobs.is_empty() {
        return Ok(());
    }
    let run = dir
        .parent()
        .and_then(Path::parent)
        .ok_or(CodecError::Invalid("averaged checkpoint run path"))?;
    verify_average_blobs(
        if run.as_os_str().is_empty() {
            Path::new(".")
        } else {
            run
        },
        &manifest.average_blobs,
    )
}

fn digest_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl Manifest {
    pub fn checkpoint_codec(&self) -> CheckpointCodec {
        self.segments[0]
            .compression
            .as_ref()
            .map_or(CheckpointCodec::Uncompressed, |metadata| metadata.codec)
    }

    pub fn regret_format(&self) -> RegretFormat {
        match (&self.integer_regrets, &self.f32_regrets) {
            (Some(metadata), _) => RegretFormat::I32 {
                units_per_chip: metadata.units_per_chip,
            },
            (None, Some(_)) => RegretFormat::F32,
            (None, None) if self.major == 4 => RegretFormat::DiscountedF64,
            (None, None) => RegretFormat::F64,
        }
    }

    pub fn validate(&self) -> Result<(), CodecError> {
        let valid_format = match (&self.integer_regrets, &self.f32_regrets) {
            (None, None) => {
                (self.format == "resident-checkpoint-v1" && self.major == 1)
                    || (self.format == "resident-checkpoint-v5" && self.major == 5)
                    || (self.format == "resident-checkpoint-v4"
                        && self.major == 4
                        && u32::try_from(self.store_generation).is_ok())
            }
            (Some(metadata), None) => {
                self.format == "resident-checkpoint-v2"
                    && self.major == 2
                    && *metadata == IntegerRegretMetadata::new(metadata.units_per_chip)
                    && self.regret_format().validate().is_ok()
            }
            (None, Some(metadata)) => {
                self.format == "resident-checkpoint-v3"
                    && self.major == 3
                    && *metadata == F32RegretMetadata::new()
            }
            (Some(_), Some(_)) => false,
        };
        let averaging =
            !self.average_blobs.is_empty() || self.trainer.get("averaging_window").is_some();
        let valid_minor = if averaging {
            self.regret_format() == RegretFormat::F64 && self.minor == 1
        } else {
            self.minor == 0
        };
        validate_average_blobs(&self.average_blobs)?;
        if !valid_format
            || !valid_minor
            || (self.major == 5 && averaging)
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
                || segment.kind != segment_kind(index, self.regret_format())
                || !digest_valid(&segment.checksum)
            {
                return Err(CodecError::Invalid("segment name, kind or checksum"));
            }
            let expected_width = segment_width(index, self.regret_format());
            if segment.width != expected_width as u32 {
                return Err(CodecError::Invalid(
                    "segment width differs from regret format",
                ));
            }
            Header::decode(segment.header(self.generation).encode())?;
            let decoded_bytes = segment
                .payload_bytes
                .checked_add(HEADER_BYTES as u64)
                .ok_or(CodecError::Invalid("manifest decoded segment length"))?;
            match &segment.compression {
                Some(metadata) if self.major == 5 => {
                    let minimum = metadata
                        .frame_count
                        .checked_mul(9)
                        .and_then(|bytes| bytes.checked_add(HEADER_BYTES as u64))
                        .ok_or(CodecError::Invalid("encoded segment extent overflow"))?;
                    if metadata.codec == CheckpointCodec::Uncompressed
                        || metadata.chunk_bytes != CHUNK_BYTES as u32
                        || metadata.frame_count != frames(segment.payload_bytes)
                        || metadata.decoded_bytes != decoded_bytes
                        || !digest_valid(&metadata.encoded_checksum)
                        || segment.file_bytes < minimum
                        || segment.file_bytes > encoded_bound(segment.payload_bytes)?
                        || self.segments[0]
                            .compression
                            .as_ref()
                            .map(|value| value.codec)
                            != Some(metadata.codec)
                    {
                        return Err(CodecError::Invalid("manifest compressed segment metadata"));
                    }
                }
                None if self.major != 5 && segment.file_bytes == decoded_bytes => {}
                _ => return Err(CodecError::Invalid("manifest segment file length or codec")),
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
    compression: Option<FrameEncoder>,
}

impl SegmentWriter {
    fn bytes(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        if let Some(compression) = &mut self.compression {
            compression.write(&mut self.writer, bytes)?;
        } else {
            self.writer.write_all(bytes)?;
        }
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
    compression: Option<FrameDecoder>,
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
        if let Some(compression) = &mut self.compression {
            compression.read(&mut self.reader, bytes)?;
        } else {
            self.reader.read_exact(bytes)?;
        }
        self.hash.update(bytes);
        Ok(())
    }
}

fn write_segment(
    dir: &PinnedDirectory,
    segment: &mut Segment,
    generation: u64,
    index: usize,
    codec: CheckpointCodec,
    boundary: &mut impl FnMut(&str) -> Result<(), CodecError>,
    write: impl FnOnce(&mut SegmentWriter) -> Result<(), CodecError>,
) -> Result<u64, CodecError> {
    boundary(&format!("before-{}-write", LABELS[index]))?;
    let file = dir.create_file(OsStr::new(&segment.name))?;
    let mut writer = SegmentWriter {
        writer: BufWriter::with_capacity(BUFFER_BYTES, TimedFile { file, io_nanos: 0 }),
        hash: blake3::Hasher::new(),
        written: 0,
        compression: None,
    };
    let header = segment.header(generation).encode();
    writer.bytes(&header)?;
    boundary(&format!("after-{}-header", LABELS[index]))?;
    if codec != CheckpointCodec::Uncompressed {
        writer.compression = Some(FrameEncoder::new(codec, &header)?);
    }
    write(&mut writer)?;
    if writer.written != segment.file_bytes {
        return Err(CodecError::Invalid("written segment extent"));
    }
    if let Some(compression) = writer.compression.take() {
        let (bytes, metadata) = compression.finish(&mut writer.writer, writer.written)?;
        segment.file_bytes = bytes;
        segment.compression = Some(metadata);
    }
    boundary(&format!("after-{}-write", LABELS[index]))?;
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
        remaining: segment
            .payload_bytes
            .checked_add(HEADER_BYTES as u64)
            .ok_or(CodecError::Invalid("decoded segment extent overflow"))?,
        compression: None,
    };
    let header_bytes = reader.bytes()?;
    let header = Header::decode(header_bytes)?;
    if header != segment.header(generation) {
        return Err(CodecError::Invalid("segment header differs from manifest"));
    }
    if let Some(metadata) = &segment.compression {
        reader.compression = Some(FrameDecoder::new(
            metadata,
            &header_bytes,
            segment.file_bytes,
        )?);
    }
    let value = read(&mut reader)?;
    if let Some(compression) = reader.compression.take() {
        compression.finish(
            segment
                .compression
                .as_ref()
                .ok_or(CodecError::Invalid("compressed metadata"))?,
        )?;
    }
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
        Segment::new(0, store.prefix_count(), store.regret_format())?,
        Segment::new(1, store.row_count(), store.regret_format())?,
        Segment::new(2, store.payload_slots(), store.regret_format())?,
    ])
}

pub fn forecast_bytes(store: &ResidentStore) -> Result<u64, CodecError> {
    forecast_bytes_with_codec(store, CheckpointCodec::Uncompressed)
}

pub fn forecast_bytes_with_codec(
    store: &ResidentStore,
    codec: CheckpointCodec,
) -> Result<u64, CodecError> {
    if codec != CheckpointCodec::Uncompressed && store.regret_format() != RegretFormat::F64 {
        return Err(CodecError::Incompatible(
            "compressed checkpoint requires f64 regrets",
        ));
    }
    segments_for(store)?
        .iter()
        .try_fold(MANIFEST_MAX_BYTES as u64, |total, segment| {
            let bytes = if codec == CheckpointCodec::Uncompressed {
                segment.file_bytes
            } else {
                encoded_bound(segment.payload_bytes)?
            };
            total
                .checked_add(bytes)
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

fn validated_timestamp(stamp: u32, generation: u64) -> Result<u32, CodecError> {
    if stamp == 0 || u64::from(stamp) > generation {
        return Err(CodecError::Invalid("discount row timestamp"));
    }
    Ok(stamp)
}

fn read_timestamp(
    reader: &mut SegmentReader,
    manifest: &Manifest,
) -> Result<Option<u32>, CodecError> {
    if manifest.regret_format() == RegretFormat::DiscountedF64 {
        Ok(Some(validated_timestamp(
            u32::from_le_bytes(reader.bytes()?),
            manifest.store_generation,
        )?))
    } else {
        Ok(None)
    }
}

fn verify_timestamp(
    reader: &mut SegmentReader,
    manifest: &Manifest,
    store: &ResidentStore,
    flat: usize,
) -> Result<(), CodecError> {
    let actual = read_timestamp(reader, manifest)?;
    let expected = store.timestamps.as_ref().map(|stamps| stamps[flat]);
    if actual != expected {
        return Err(CodecError::Invalid(
            "row timestamp differs from frozen store",
        ));
    }
    Ok(())
}

pub(crate) fn admitted_scratch(
    store: &ResidentStore,
    codec: CheckpointCodec,
) -> Result<(), CodecError> {
    check(
        "other",
        add(
            store.allocated().other,
            CODEC_OTHER_SCRATCH_BYTES + codec.scratch_bytes(),
        )?,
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
        CheckpointCodec::Uncompressed,
        boundary,
    )
    .map(|(manifest, _)| manifest)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_segments_in(
    dir: &PinnedDirectory,
    store: &ResidentStore,
    generation: u64,
    parent: Option<ParentIdentity>,
    trainer: serde_json::Value,
    logical_digest: String,
    codec: CheckpointCodec,
    mut boundary: impl FnMut(&str) -> Result<(), CodecError>,
) -> Result<(Manifest, SegmentWriteTimings), CodecError> {
    if codec != CheckpointCodec::Uncompressed
        && (store.regret_format() != RegretFormat::F64 || trainer.get("averaging_window").is_some())
    {
        return Err(CodecError::Incompatible(
            "compressed checkpoint requires non-averaged f64 regrets",
        ));
    }
    admitted_scratch(store, codec)?;
    let mut segments = segments_for(store)?;
    let mut timings = SegmentWriteTimings::default();
    let history_io = write_segment(
        dir,
        &mut segments[0],
        generation,
        0,
        codec,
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
        codec,
        &mut boundary,
        |writer| {
            visit_offset_order(store, &mut timings, |flat, entry| {
                writer.bytes(&row_record(
                    entry,
                    &store.layout_at(flat, Descriptor::decode(entry.descriptor)?)?,
                ))?;
                if let Some(timestamps) = &store.timestamps {
                    writer.bytes(
                        &validated_timestamp(timestamps[flat], store.generation)?.to_le_bytes(),
                    )?;
                }
                Ok(())
            })
        },
    )?;
    let regrets_io = write_segment(
        dir,
        &mut segments[2],
        generation,
        2,
        codec,
        &mut boundary,
        |writer| {
            match store.payload.view(0..store.used) {
                RegretView::F64(values) | RegretView::DiscountedF64 { values, .. } => {
                    if baseline_persistence() {
                        for &regret in values {
                            if !regret.is_finite() {
                                return Err(StoreError::Numeric("resident regret").into());
                            }
                            writer.bytes(&regret.to_bits().to_le_bytes())?;
                        }
                    } else {
                        let mut buffer = [0; BUFFER_BYTES];
                        for values in values.chunks(BUFFER_BYTES / REGRET_WIDTH) {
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
                }
                RegretView::F32(values) => {
                    let mut buffer = [0; BUFFER_BYTES];
                    for values in values.chunks(BUFFER_BYTES / F32_WIDTH) {
                        let bytes = &mut buffer[..values.len() * F32_WIDTH];
                        for (&value, output) in
                            values.iter().zip(bytes.as_chunks_mut::<F32_WIDTH>().0)
                        {
                            if !value.is_finite() {
                                return Err(StoreError::Numeric("resident f32 regret").into());
                            }
                            output.copy_from_slice(&value.to_bits().to_le_bytes());
                        }
                        writer.bytes(bytes)?;
                    }
                }
                RegretView::I32 { units, .. } => {
                    let mut buffer = [0; BUFFER_BYTES];
                    for values in units.chunks(BUFFER_BYTES / INTEGER_WIDTH) {
                        let bytes = &mut buffer[..values.len() * INTEGER_WIDTH];
                        for (&value, output) in
                            values.iter().zip(bytes.as_chunks_mut::<INTEGER_WIDTH>().0)
                        {
                            output.copy_from_slice(&value.to_le_bytes());
                        }
                        writer.bytes(bytes)?;
                    }
                }
            }
            Ok(())
        },
    )?;
    let integer_regrets = match store.regret_format() {
        RegretFormat::F64 | RegretFormat::DiscountedF64 | RegretFormat::F32 => None,
        RegretFormat::I32 { units_per_chip } => Some(IntegerRegretMetadata::new(units_per_chip)),
    };
    let f32_regrets = (store.regret_format() == RegretFormat::F32).then(F32RegretMetadata::new);
    let (format, major) = match store.regret_format() {
        RegretFormat::F64 if codec != CheckpointCodec::Uncompressed => {
            ("resident-checkpoint-v5", 5)
        }
        RegretFormat::F64 => ("resident-checkpoint-v1", 1),
        RegretFormat::I32 { .. } => ("resident-checkpoint-v2", 2),
        RegretFormat::F32 => ("resident-checkpoint-v3", 3),
        RegretFormat::DiscountedF64 => ("resident-checkpoint-v4", 4),
    };
    let manifest = Manifest {
        format: format.to_owned(),
        major,
        minor: u16::from(trainer.get("averaging_window").is_some()),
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
        integer_regrets,
        f32_regrets,
        average_blobs: Vec::new(),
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
    manifest.validate()?;
    verify_generation_average_blobs(dir, manifest)?;
    verify_integrity_in(&PinnedDirectory::open(dir)?, manifest)
}

pub(crate) fn verify_integrity_in(
    dir: &PinnedDirectory,
    manifest: &Manifest,
) -> Result<(), CodecError> {
    manifest.validate()?;
    if manifest.major == 5 {
        check(
            "other",
            CODEC_OTHER_SCRATCH_BYTES + manifest.checkpoint_codec().scratch_bytes(),
            manifest.limits.ledger.other,
        )?;
    }
    for segment in &manifest.segments {
        read_segment(dir, segment, manifest.generation, |reader| {
            verify_payload(reader, segment.kind)
        })?;
    }
    Ok(())
}

fn verify_payload(reader: &mut SegmentReader, kind: u16) -> Result<(), CodecError> {
    let mut buffer = [0; BUFFER_BYTES];
    while reader.remaining > 0 {
        let len = reader.remaining.min(BUFFER_BYTES as u64) as usize;
        let bytes = &mut buffer[..len];
        reader.read(bytes)?;
        if kind == F32_KIND
            && bytes
                .as_chunks::<F32_WIDTH>()
                .0
                .iter()
                .any(|bits| !f32::from_bits(u32::from_le_bytes(*bits)).is_finite())
        {
            return Err(CodecError::Invalid("nonfinite f32 regret"));
        }
    }
    Ok(())
}

/// Bound compact-format record geometry and validate all checksums before reserving
/// the resident slabs. Full prefix topology and exact-key uniqueness are
/// independently checked while reconstructing the dictionary and index.
fn verify_compact_preallocation(
    dir: &PinnedDirectory,
    manifest: &Manifest,
) -> Result<(), CodecError> {
    let [history, rows, regrets] = &manifest.segments;
    read_segment(dir, history, manifest.generation, |reader| {
        for expected in 1..=history.count {
            let (id, node) = read_prefix(reader.bytes()?)?;
            let valid_node = if id == crate::ROOT {
                node.parent == 0 && node.edge == Edge::Street(0)
            } else {
                node.parent != 0
                    && node.parent < id
                    && match node.edge {
                        Edge::Action(action) => usize::from(action) < MAX_WIDTH,
                        Edge::Street(street) => (1..=3).contains(&street),
                    }
            };
            if id != expected || !valid_node {
                return Err(CodecError::Invalid("prefix record bounds"));
            }
        }
        Ok(())
    })?;
    let extent = usize::try_from(regrets.count)
        .map_err(|_| CodecError::Invalid("payload count overflow"))?;
    read_segment(dir, rows, manifest.generation, |reader| {
        let mut cursor = 0;
        for _ in 0..rows.count {
            let (key, descriptor, _) = read_row(reader.bytes()?, manifest.namespace)?;
            read_timestamp(reader, manifest)?;
            if descriptor.offset() != cursor || key.history() > history.count {
                return Err(CodecError::Invalid("row record bounds"));
            }
            cursor = descriptor.span(extent)?.end;
        }
        if cursor != extent {
            return Err(CodecError::Invalid("payload extent differs from row spans"));
        }
        Ok(())
    })?;
    read_segment(dir, regrets, manifest.generation, |reader| {
        verify_payload(reader, regrets.kind)
    })
}

pub fn verify_segments(
    dir: &Path,
    manifest: &Manifest,
    store: &ResidentStore,
) -> Result<(), CodecError> {
    manifest.validate()?;
    verify_generation_average_blobs(dir, manifest)?;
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
    admitted_scratch(store, manifest.checkpoint_codec())?;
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
        || manifest.regret_format() != store.regret_format()
        || manifest.store_generation != store.generation
        || manifest.next_pass != store.next_pass
        || manifest.physical_digest != digest
    {
        return Err(CodecError::Invalid("manifest differs from frozen store"));
    }
    let expected = segments_for(store)?;
    for (expected, actual) in expected.iter().zip(&manifest.segments) {
        if expected.count != actual.count || expected.width != actual.width {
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
                    verify_timestamp(reader, manifest, store, flat)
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
            verify_timestamp(reader, manifest, store, flat)?;
        }
        if cursor != store.used {
            return Err(CodecError::Invalid("resident extent or row count"));
        }
        Ok(())
    })?;
    read_segment(dir, &manifest.segments[2], manifest.generation, |reader| {
        match store.payload.view(0..store.used) {
            RegretView::F64(values) | RegretView::DiscountedF64 { values, .. } => {
                if written_digest.is_none() {
                    for &value in values {
                        if reader.bytes::<REGRET_WIDTH>()? != value.to_bits().to_le_bytes() {
                            return Err(CodecError::Invalid("regret differs from frozen store"));
                        }
                    }
                } else {
                    let mut buffer = [0; BUFFER_BYTES];
                    for values in values.chunks(BUFFER_BYTES / REGRET_WIDTH) {
                        let bytes = &mut buffer[..values.len() * REGRET_WIDTH];
                        reader.read(bytes)?;
                        for (&value, input) in
                            values.iter().zip(bytes.as_chunks::<REGRET_WIDTH>().0)
                        {
                            if *input != value.to_bits().to_le_bytes() {
                                return Err(CodecError::Invalid(
                                    "regret differs from frozen store",
                                ));
                            }
                        }
                    }
                }
            }
            RegretView::F32(values) => {
                let mut buffer = [0; BUFFER_BYTES];
                for values in values.chunks(BUFFER_BYTES / F32_WIDTH) {
                    let bytes = &mut buffer[..values.len() * F32_WIDTH];
                    reader.read(bytes)?;
                    for (&value, input) in values.iter().zip(bytes.as_chunks::<F32_WIDTH>().0) {
                        if !value.is_finite() || *input != value.to_bits().to_le_bytes() {
                            return Err(CodecError::Invalid(
                                "f32 regret differs from frozen store",
                            ));
                        }
                    }
                }
            }
            RegretView::I32 { units, .. } => {
                let mut buffer = [0; BUFFER_BYTES];
                for values in units.chunks(BUFFER_BYTES / INTEGER_WIDTH) {
                    let bytes = &mut buffer[..values.len() * INTEGER_WIDTH];
                    reader.read(bytes)?;
                    for (&value, input) in values.iter().zip(bytes.as_chunks::<INTEGER_WIDTH>().0) {
                        if *input != value.to_le_bytes() {
                            return Err(CodecError::Invalid("regret differs from frozen store"));
                        }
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
    restore_segments_with_format(dir, manifest, expected_namespace, limits, RegretFormat::F64)
}

pub fn restore_segments_with_format(
    dir: &Path,
    manifest: &Manifest,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    format: RegretFormat,
) -> Result<ResidentStore, CodecError> {
    manifest.validate()?;
    verify_generation_average_blobs(dir, manifest)?;
    restore_segments_in(
        &PinnedDirectory::open(dir)?,
        manifest,
        expected_namespace,
        limits,
        format,
    )
}

pub(crate) fn restore_segments_in(
    dir: &PinnedDirectory,
    manifest: &Manifest,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    format: RegretFormat,
) -> Result<ResidentStore, CodecError> {
    manifest.validate()?;
    if manifest.namespace != expected_namespace {
        return Err(CodecError::Incompatible("resident namespace"));
    }
    if manifest.limits != limits {
        return Err(CodecError::Incompatible("resident capacities"));
    }
    if manifest.regret_format() != format {
        return Err(CodecError::Incompatible("resident regret format"));
    }
    reconstruct_segments(dir, manifest, expected_namespace, limits, format).map(|(store, _)| store)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct ConversionStreetDrift {
    pub rows: u64,
    pub slots: u64,
    pub changed_values: u64,
    pub positive_support_losses: u64,
    pub positive_support_gains: u64,
    pub uniform_fallback_changes: u64,
    pub sum_absolute_error_chips: f64,
    pub maximum_absolute_error_chips: f64,
    pub min_units: Option<i32>,
    pub max_units: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_f32_bits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_f32_bits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underflow_to_zero: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ConversionDrift {
    pub streets: [ConversionStreetDrift; 4],
}

/// Conversion is a diagnostic second streaming pass over a manifest whose full
/// physical and logical state the caller already verified. The exact manifest
/// digest binds that verification to the files being reopened here. Drop the
/// source arena before calling to retain a single admitted resident payload.
pub fn convert_verified_f64_segments(
    dir: &Path,
    expected_manifest_digest: &str,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    units_per_chip: u32,
) -> Result<(ResidentStore, ConversionDrift), CodecError> {
    convert_verified_f64_segments_to_format(
        dir,
        expected_manifest_digest,
        expected_namespace,
        limits,
        RegretFormat::I32 { units_per_chip },
    )
}

/// Diagnostic conversion of verified f64 cumulative balances to binary32.
pub fn convert_verified_f64_segments_to_f32(
    dir: &Path,
    expected_manifest_digest: &str,
    expected_namespace: Namespace,
    limits: ResidentLimits,
) -> Result<(ResidentStore, ConversionDrift), CodecError> {
    convert_verified_f64_segments_to_format(
        dir,
        expected_manifest_digest,
        expected_namespace,
        limits,
        RegretFormat::F32,
    )
}

fn convert_verified_f64_segments_to_format(
    dir: &Path,
    expected_manifest_digest: &str,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    format: RegretFormat,
) -> Result<(ResidentStore, ConversionDrift), CodecError> {
    let dir = PinnedDirectory::open(dir)?;
    let (manifest, digest) = read_manifest_in(&dir)?;
    if digest != expected_manifest_digest {
        return Err(CodecError::Invalid("conversion source manifest digest"));
    }
    if manifest.regret_format() != RegretFormat::F64 {
        return Err(CodecError::Incompatible("conversion source must be f64"));
    }
    if !manifest.average_blobs.is_empty() || manifest.trainer.get("averaging_window").is_some() {
        return Err(CodecError::Incompatible(
            "conversion source includes averaging contributions",
        ));
    }
    if manifest.namespace != expected_namespace || manifest.limits != limits {
        return Err(CodecError::Incompatible(
            "conversion source geometry or namespace",
        ));
    }
    format.validate()?;
    reconstruct_segments(&dir, &manifest, expected_namespace, limits, format)
}

fn convert_payload<T>(
    dir: &PinnedDirectory,
    manifest: &Manifest,
    prefixes: &crate::PrefixDictionary,
    regrets: &mut SegmentReader,
    payload: &mut [T],
    drift: &mut ConversionDrift,
    mut convert: impl FnMut(
        f64,
        &crate::LogicalKey,
        ActionToken,
        &mut ConversionStreetDrift,
    ) -> Result<(T, f64), StoreError>,
) -> Result<(), CodecError> {
    read_segment(dir, &manifest.segments[1], manifest.generation, |rows| {
        let mut path = [Edge::Action(0); 244];
        let mut logical = crate::LogicalKey {
            path: Vec::new(),
            actor: 0,
            street: 0,
            bucket: 0,
        };
        logical
            .path
            .try_reserve_exact(path.len())
            .map_err(|_| StoreError::Allocation)?;
        for _ in 0..manifest.segments[1].count {
            let (key, desc, actions) = read_row(rows.bytes()?, manifest.namespace)?;
            let path = prefixes.expand_into(key.history(), &mut path)?;
            logical.path.clear();
            logical.path.extend_from_slice(path);
            logical.actor = key.actor();
            logical.street = key.street();
            logical.bucket = key.bucket();
            let stats = &mut drift.streets[usize::from(key.street())];
            stats.rows += 1;
            let mut source_positive = false;
            let mut target_positive = false;
            let extent = payload.len();
            for (value, &action) in payload[desc.span(extent)?]
                .iter_mut()
                .zip(&actions[..desc.width()])
            {
                let source = f64::from_bits(u64::from_le_bytes(regrets.bytes()?));
                let (target, chips) = convert(source, &logical, action, stats)?;
                let error = (source - chips).abs();
                stats.slots += 1;
                stats.changed_values += u64::from(source != chips);
                stats.positive_support_losses += u64::from(source > 0.0 && chips <= 0.0);
                stats.positive_support_gains += u64::from(source <= 0.0 && chips > 0.0);
                stats.sum_absolute_error_chips += error;
                stats.maximum_absolute_error_chips = stats.maximum_absolute_error_chips.max(error);
                source_positive |= source > 0.0;
                target_positive |= chips > 0.0;
                *value = target;
            }
            stats.uniform_fallback_changes += u64::from(source_positive != target_positive);
        }
        Ok(())
    })
}

fn reconstruct_segments(
    dir: &PinnedDirectory,
    manifest: &Manifest,
    expected_namespace: Namespace,
    limits: ResidentLimits,
    format: RegretFormat,
) -> Result<(ResidentStore, ConversionDrift), CodecError> {
    let converting = manifest.regret_format() != format;
    let mut conversion_drift = ConversionDrift::default();
    // A forged claim cannot increase allocation ceilings beyond the requested limits.
    check(
        "other",
        add(
            ResidentStore::other_metadata_bytes(),
            CODEC_OTHER_SCRATCH_BYTES + manifest.checkpoint_codec().scratch_bytes(),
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
    // Compact checkpoints require checksum and record bounds admission before
    // allocating the arena. The reconstruction then checks full topology and
    // independently verifies checksums again while reading payload records.
    if format != RegretFormat::F64 {
        verify_compact_preallocation(dir, manifest)?;
    }
    let mut store = ResidentStore::new_with_format(expected_namespace, limits, format)?;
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
            let timestamp = read_timestamp(reader, manifest)?;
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
            if let Some(timestamp) = timestamp {
                store.timestamps.as_mut().expect("discount format")[flat] = timestamp;
            }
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
        match &mut store.payload {
            crate::arena::Payload::F64(payload) => {
                if baseline_persistence() {
                    for value in &mut payload[..extent] {
                        *value = f64::from_bits(u64::from_le_bytes(reader.bytes()?));
                        if !value.is_finite() {
                            return Err(CodecError::Invalid("nonfinite regret"));
                        }
                    }
                } else {
                    let mut buffer = [0; BUFFER_BYTES];
                    for values in payload[..extent].chunks_mut(BUFFER_BYTES / REGRET_WIDTH) {
                        let bytes = &mut buffer[..values.len() * REGRET_WIDTH];
                        reader.read(bytes)?;
                        for (value, input) in
                            values.iter_mut().zip(bytes.as_chunks::<REGRET_WIDTH>().0)
                        {
                            *value = f64::from_bits(u64::from_le_bytes(*input));
                            if !value.is_finite() {
                                return Err(CodecError::Invalid("nonfinite regret"));
                            }
                        }
                    }
                }
            }
            crate::arena::Payload::I32 {
                units,
                units_per_chip,
            } if converting => {
                convert_payload(
                    dir,
                    manifest,
                    &store.prefixes,
                    reader,
                    &mut units[..extent],
                    &mut conversion_drift,
                    |source, key, action, stats| {
                        let (target, _) = crate::checked_integer_update(
                            0,
                            source,
                            *units_per_chip,
                            key,
                            action,
                            manifest.store_generation,
                        )?;
                        stats.min_units =
                            Some(stats.min_units.map_or(target, |old| old.min(target)));
                        stats.max_units =
                            Some(stats.max_units.map_or(target, |old| old.max(target)));
                        Ok((target, f64::from(target) / f64::from(*units_per_chip)))
                    },
                )?;
            }
            crate::arena::Payload::F32(payload) if converting => {
                for stats in &mut conversion_drift.streets {
                    stats.underflow_to_zero = Some(0);
                }
                convert_payload(
                    dir,
                    manifest,
                    &store.prefixes,
                    reader,
                    &mut payload[..extent],
                    &mut conversion_drift,
                    |source, key, action, stats| {
                        let target = crate::numeric::checked_f32_conversion(
                            source,
                            key,
                            action,
                            manifest.store_generation,
                        )?;
                        if stats
                            .min_f32_bits
                            .is_none_or(|old| target.total_cmp(&f32::from_bits(old)).is_lt())
                        {
                            stats.min_f32_bits = Some(target.to_bits());
                        }
                        if stats
                            .max_f32_bits
                            .is_none_or(|old| target.total_cmp(&f32::from_bits(old)).is_gt())
                        {
                            stats.max_f32_bits = Some(target.to_bits());
                        }
                        stats.underflow_to_zero = Some(
                            stats.underflow_to_zero.unwrap_or(0)
                                + u64::from(source != 0.0 && target == 0.0),
                        );
                        Ok((target, f64::from(target)))
                    },
                )?;
            }
            crate::arena::Payload::F32(payload) => {
                let mut buffer = [0; BUFFER_BYTES];
                for values in payload[..extent].chunks_mut(BUFFER_BYTES / F32_WIDTH) {
                    let bytes = &mut buffer[..values.len() * F32_WIDTH];
                    reader.read(bytes)?;
                    for (value, input) in values.iter_mut().zip(bytes.as_chunks::<F32_WIDTH>().0) {
                        *value = f32::from_bits(u32::from_le_bytes(*input));
                        if !value.is_finite() {
                            return Err(CodecError::Invalid("nonfinite f32 regret"));
                        }
                    }
                }
            }
            crate::arena::Payload::I32 { units, .. } => {
                let mut buffer = [0; BUFFER_BYTES];
                for values in units[..extent].chunks_mut(BUFFER_BYTES / INTEGER_WIDTH) {
                    let bytes = &mut buffer[..values.len() * INTEGER_WIDTH];
                    reader.read(bytes)?;
                    for (value, input) in
                        values.iter_mut().zip(bytes.as_chunks::<INTEGER_WIDTH>().0)
                    {
                        *value = i32::from_le_bytes(*input);
                    }
                }
            }
        }
        Ok(())
    })?;
    store.used = extent;
    store.generation = manifest.store_generation;
    store.next_pass = manifest.next_pass;
    if !converting && store.physical_digest() != manifest.physical_digest {
        return Err(CodecError::Invalid("reconstructed physical digest"));
    }
    Ok((store, conversion_drift))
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
    fn f32_conversion_round_trip_and_equal_width_isolation() {
        let namespace = Namespace {
            rules: [1; 32],
            menu: [2; 32],
            artifact: [3; 32],
            buckets: [169, 4, 4, 4],
        };
        let limits = ResidentLimits::default();
        let rows: Vec<_> = [
            [-0.0, -f64::from_bits((1023 - 150) << 52)],
            [
                f64::from_bits(0xc1826fd387b50df4),
                f64::from_bits((1023 - 149) << 52),
            ],
        ]
        .into_iter()
        .enumerate()
        .map(|(index, regrets)| LogicalRow {
            key: LogicalKey {
                path: vec![],
                actor: 2,
                street: 0,
                bucket: index as u16 + 1,
            },
            actions: vec![
                ActionToken { tag: 0, total: 0 },
                ActionToken { tag: 2, total: 0 },
            ],
            regrets: regrets.to_vec(),
        })
        .collect();
        let source = ResidentStore::import(namespace, limits, &rows, 96, 96).unwrap();
        let source_dir = tempfile::tempdir().unwrap();
        let source_manifest = write_segments(
            source_dir.path(),
            &source,
            1,
            None,
            serde_json::Value::Null,
            "0".repeat(64),
            |_| Ok(()),
        )
        .unwrap();
        let source_digest =
            write_manifest(source_dir.path(), &source_manifest, |_| Ok(())).unwrap();
        verify_segments(source_dir.path(), &source_manifest, &source).unwrap();
        drop(source);
        let (converted, drift) = convert_verified_f64_segments_to_f32(
            source_dir.path(),
            &source_digest,
            namespace,
            limits,
        )
        .unwrap();
        assert_eq!(converted.next_pass(), 96);
        assert_eq!(converted.generation(), 96);
        assert_eq!(drift.streets[0].slots, 4);
        assert_eq!(drift.streets[0].underflow_to_zero, Some(1));
        assert_eq!(drift.streets[0].min_f32_bits, Some(0xcc137e9c));
        assert_eq!(drift.streets[0].max_f32_bits, Some(1));
        assert_eq!(read_manifest(source_dir.path()).unwrap().1, source_digest);
        verify_integrity(source_dir.path(), &source_manifest).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let manifest = write_segments(
            dir.path(),
            &converted,
            1,
            None,
            serde_json::Value::Null,
            "0".repeat(64),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(manifest.format, "resident-checkpoint-v3");
        assert_eq!(manifest.regret_format(), RegretFormat::F32);
        assert_eq!(manifest.segments[2].kind, F32_KIND);
        assert_eq!(manifest.segments[2].width, 4);
        assert_eq!(
            manifest.segments[2].payload_bytes * 2,
            source_manifest.segments[2].payload_bytes
        );
        let path = dir.path().join(&manifest.segments[2].name);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..8], b"RINRES03");
        let bits: Vec<u32> = bytes[HEADER_BYTES..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bits| u32::from_le_bytes(*bits))
            .collect();
        assert_eq!(bits, [0x80000000, 0x80000000, 0xcc137e9c, 1]);
        verify_segments(dir.path(), &manifest, &converted).unwrap();
        let restored = restore_segments_with_format(
            dir.path(),
            &manifest,
            namespace,
            limits,
            RegretFormat::F32,
        )
        .unwrap();
        assert_eq!(restored.physical_digest(), converted.physical_digest());
        assert!(restore_segments(dir.path(), &manifest, namespace, limits).is_err());
        let integer = RegretFormat::I32 { units_per_chip: 1 };
        assert!(
            restore_segments_with_format(dir.path(), &manifest, namespace, limits, integer)
                .is_err()
        );

        let mut malformed = manifest.clone();
        malformed.f32_regrets.as_mut().unwrap().rounding = "toward-zero".into();
        assert!(malformed.validate().is_err());
        malformed = manifest.clone();
        malformed.integer_regrets = Some(IntegerRegretMetadata::new(1));
        assert!(malformed.validate().is_err());

        // Both payload formats occupy four bytes but their type tags are
        // distinct. A recomputed segment checksum cannot legitimize a swap.
        let mut swapped = bytes.clone();
        swapped[..HEADER_BYTES]
            .copy_from_slice(&Segment::new(2, 4, integer).unwrap().header(1).encode());
        let mut forged = manifest.clone();
        forged.segments[2].checksum = blake3::hash(&swapped).to_hex().to_string();
        std::fs::write(&path, swapped).unwrap();
        assert!(
            restore_segments_with_format(dir.path(), &forged, namespace, limits, RegretFormat::F32)
                .is_err()
        );

        for nonfinite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut damaged = bytes.clone();
            damaged[HEADER_BYTES..HEADER_BYTES + 4]
                .copy_from_slice(&nonfinite.to_bits().to_le_bytes());
            let mut forged = manifest.clone();
            forged.segments[2].checksum = blake3::hash(&damaged).to_hex().to_string();
            std::fs::write(&path, damaged).unwrap();
            assert!(matches!(
                verify_integrity(dir.path(), &forged),
                Err(CodecError::Invalid("nonfinite f32 regret"))
            ));
            assert!(matches!(
                restore_segments_with_format(
                    dir.path(),
                    &forged,
                    namespace,
                    limits,
                    RegretFormat::F32
                ),
                Err(CodecError::Invalid("nonfinite f32 regret"))
            ));
        }

        // Even finite modified values with a correct checksum fail the raw
        // physical digest check.
        let mut changed = bytes;
        changed[HEADER_BYTES] ^= 1;
        let mut forged = manifest.clone();
        forged.segments[2].checksum = blake3::hash(&changed).to_hex().to_string();
        std::fs::write(path, changed).unwrap();
        assert!(matches!(
            restore_segments_with_format(dir.path(), &forged, namespace, limits, RegretFormat::F32),
            Err(CodecError::Invalid("reconstructed physical digest"))
        ));
    }

    #[test]
    fn integer_conversion_round_trip_and_format_refusals() {
        let namespace = Namespace {
            rules: [1; 32],
            menu: [2; 32],
            artifact: [3; 32],
            buckets: [169, 4, 4, 4],
        };
        let limits = ResidentLimits::default();
        let source = ResidentStore::import(
            namespace,
            limits,
            &[LogicalRow {
                key: LogicalKey {
                    path: vec![],
                    actor: 2,
                    street: 0,
                    bucket: 1,
                },
                actions: vec![
                    ActionToken { tag: 0, total: 0 },
                    ActionToken { tag: 2, total: 0 },
                ],
                regrets: vec![-1.5, 0.5],
            }],
            96,
            96,
        )
        .unwrap();
        let source_dir = tempfile::tempdir().unwrap();
        let source_manifest = write_segments(
            source_dir.path(),
            &source,
            1,
            None,
            serde_json::Value::Null,
            "0".repeat(64),
            |_| Ok(()),
        )
        .unwrap();
        let source_digest =
            write_manifest(source_dir.path(), &source_manifest, |_| Ok(())).unwrap();
        verify_segments(source_dir.path(), &source_manifest, &source).unwrap();
        drop(source);
        let (converted, drift) =
            convert_verified_f64_segments(source_dir.path(), &source_digest, namespace, limits, 1)
                .unwrap();
        assert_eq!(converted.next_pass(), 96);
        assert_eq!(converted.generation(), 96);
        assert_eq!(drift.streets[0].slots, 2);
        assert_eq!(drift.streets[0].changed_values, 2);
        assert_eq!(drift.streets[0].maximum_absolute_error_chips, 0.5);
        assert_eq!(drift.streets[0].positive_support_losses, 1);
        assert_eq!(drift.streets[0].uniform_fallback_changes, 1);

        let dir = tempfile::tempdir().unwrap();
        let manifest = write_segments(
            dir.path(),
            &converted,
            1,
            None,
            serde_json::Value::Null,
            "0".repeat(64),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(manifest.format, "resident-checkpoint-v2");
        assert_eq!(manifest.segments[2].width, 4);
        assert_eq!(
            manifest.segments[2].payload_bytes * 2,
            source_manifest.segments[2].payload_bytes
        );
        let bytes = std::fs::read(dir.path().join(&manifest.segments[2].name)).unwrap();
        assert_eq!(&bytes[..8], b"RINRES02");
        assert_eq!(&bytes[HEADER_BYTES..], &[254, 255, 255, 255, 0, 0, 0, 0]);
        verify_segments(dir.path(), &manifest, &converted).unwrap();
        let format = RegretFormat::I32 { units_per_chip: 1 };
        let restored =
            restore_segments_with_format(dir.path(), &manifest, namespace, limits, format).unwrap();
        assert_eq!(restored.physical_digest(), converted.physical_digest());
        assert!(restore_segments(dir.path(), &manifest, namespace, limits).is_err());
        assert!(
            restore_segments_with_format(
                dir.path(),
                &manifest,
                namespace,
                limits,
                RegretFormat::I32 { units_per_chip: 4 },
            )
            .is_err()
        );
        let mut wrong_scale = manifest.clone();
        wrong_scale.integer_regrets.as_mut().unwrap().units_per_chip = 4;
        assert!(verify_segments(dir.path(), &wrong_scale, &converted).is_err());

        let mut corrupt = bytes.clone();
        corrupt[HEADER_BYTES] ^= 1;
        std::fs::write(dir.path().join(&manifest.segments[2].name), &corrupt).unwrap();
        assert!(
            restore_segments_with_format(dir.path(), &manifest, namespace, limits, format).is_err()
        );
        let mut forged = manifest.clone();
        forged.segments[2].checksum = blake3::hash(&corrupt).to_hex().to_string();
        assert!(
            restore_segments_with_format(dir.path(), &forged, namespace, limits, format).is_err()
        );

        let mut malformed = manifest.clone();
        let mut segment = Segment::new(2, 2, RegretFormat::F64).unwrap();
        let mut malformed_bytes = segment.header(1).encode().to_vec();
        malformed_bytes.resize(segment.file_bytes as usize, 0);
        segment.checksum = blake3::hash(&malformed_bytes).to_hex().to_string();
        malformed.segments[2] = segment;
        std::fs::write(dir.path().join(&manifest.segments[2].name), malformed_bytes).unwrap();
        assert!(
            restore_segments_with_format(dir.path(), &malformed, namespace, limits, format)
                .is_err()
        );
    }

    #[test]
    fn integer_recovery_preserves_current_and_rejects_mixed_parent() {
        recovery_preserves_current_and_rejects_mixed_parent(
            RegretFormat::I32 { units_per_chip: 4 },
            RegretFormat::F64,
        );
    }

    #[test]
    fn f32_recovery_preserves_current_and_rejects_equal_width_parent() {
        recovery_preserves_current_and_rejects_mixed_parent(
            RegretFormat::F32,
            RegretFormat::I32 { units_per_chip: 4 },
        );
    }

    fn recovery_preserves_current_and_rejects_mixed_parent(
        format: RegretFormat,
        incompatible_format: RegretFormat,
    ) {
        use crate::{
            publish::{WriterLock, publish, publish_with_boundary},
            restore::recover_with_format,
        };

        let namespace = Namespace {
            rules: [1; 32],
            menu: [2; 32],
            artifact: [3; 32],
            buckets: [169, 4, 4, 4],
        };
        let limits = ResidentLimits::default();
        let mut store = ResidentStore::new_with_format(namespace, limits, format).unwrap();
        let update = crate::Update {
            key: LogicalKey {
                path: vec![],
                actor: 2,
                street: 0,
                bucket: 1,
            },
            actions: vec![
                ActionToken { tag: 0, total: 0 },
                ActionToken { tag: 2, total: 0 },
            ],
            deltas: vec![0.5, -1.5],
        };
        store
            .commit(
                store
                    .prepare_epoch(
                        std::slice::from_ref(&update),
                        0,
                        0,
                        96,
                        crate::ProbeStats::default(),
                        0,
                    )
                    .unwrap(),
            )
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let lock = WriterLock::acquire(dir.path()).unwrap();
        let first = publish(
            &lock,
            &store,
            serde_json::Value::Null,
            "0".repeat(64),
            None,
            2,
            0,
            |_| Ok(u64::MAX),
        )
        .unwrap();
        let first_digest = store.physical_digest();
        let checkpoints = dir.path().join("checkpoints");
        let pointer = std::fs::read(checkpoints.join("CURRENT")).unwrap();

        let mut incompatible =
            ResidentStore::new_with_format(namespace, limits, incompatible_format).unwrap();
        incompatible
            .commit(
                incompatible
                    .prepare_epoch(
                        std::slice::from_ref(&update),
                        0,
                        0,
                        96,
                        crate::ProbeStats::default(),
                        0,
                    )
                    .unwrap(),
            )
            .unwrap();
        assert!(matches!(
            publish(
                &lock,
                &incompatible,
                serde_json::Value::Null,
                "0".repeat(64),
                Some(first.identity.clone()),
                2,
                0,
                |_| Ok(u64::MAX)
            ),
            Err(CodecError::Incompatible("checkpoint parent regret format"))
        ));
        assert_eq!(std::fs::read(checkpoints.join("CURRENT")).unwrap(), pointer);

        store
            .commit(
                store
                    .prepare_epoch(
                        &[update],
                        store.generation(),
                        store.next_pass(),
                        96,
                        crate::ProbeStats::default(),
                        0,
                    )
                    .unwrap(),
            )
            .unwrap();
        let interrupted = publish_with_boundary(
            &lock,
            &store,
            serde_json::Value::Null,
            "0".repeat(64),
            Some(first.identity.clone()),
            2,
            0,
            |_| Ok(u64::MAX),
            |boundary| {
                if boundary == "before-pointer-replace" {
                    return Err(CodecError::Interrupted {
                        boundary: boundary.into(),
                    });
                }
                Ok(())
            },
        );
        assert!(matches!(interrupted, Err(CodecError::Interrupted { .. })));
        drop(lock);
        let recovered = recover_with_format(
            &checkpoints,
            namespace,
            limits,
            format,
            |_| Ok(()),
            |store, _| Ok(store),
        )
        .unwrap();
        assert_eq!(recovered.receipt.identity, first.identity);
        assert_eq!(recovered.value.physical_digest(), first_digest);
        drop(recovered);
        assert!(matches!(
            recover_with_format(
                &checkpoints,
                namespace,
                limits,
                incompatible_format,
                |_| Ok(()),
                |store, _| Ok(store)
            ),
            Err(CodecError::Incompatible("resident regret format"))
        ));
        let lock = WriterLock::acquire(dir.path()).unwrap();
        let latest = publish(
            &lock,
            &store,
            serde_json::Value::Null,
            "0".repeat(64),
            Some(first.identity),
            2,
            0,
            |_| Ok(u64::MAX),
        )
        .unwrap();
        drop(lock);
        let recovered = recover_with_format(
            &checkpoints,
            namespace,
            limits,
            format,
            |_| Ok(()),
            |store, _| Ok(store),
        )
        .unwrap();
        assert_eq!(latest.identity, recovered.receipt.identity);
        assert_eq!(store.physical_digest(), recovered.value.physical_digest());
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
