//! Bounded canonical export and complete streamed source/blueprint comparison.
use std::{
    io::{self, BufWriter, Write},
    mem::size_of,
    path::Path,
};

use rinnegan_store::policy::{
    DecisionKey, PolicyDecodeError, PolicyRow, SourceLimits, read_source, write_actions, write_key,
};
use serde::Serialize;

use crate::codec::{
    Blueprint, BlueprintError, BlueprintMetadata, EncodedProbabilities, Encoding, FALLBACK,
    FOOTER_BYTES, MAGIC, MAX_METADATA_BYTES, NAMESPACE, ReaderLimits, SEATS, TV_TOLERANCE,
    content_digest, quantize_f32, street_index, total_variation,
};

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub limits: ReaderLimits,
    pub buckets: [u16; 3],
    pub variant: String,
    pub variant_fingerprint: String,
    pub generation: String,
    pub encoding: Encoding,
    pub expected_source_digest: Option<String>,
    pub buffer_bytes: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExportReceipt {
    pub metadata: BlueprintMetadata,
    pub digest: String,
    pub file_bytes: u64,
    pub index_bytes: usize,
    pub elapsed_nanos: u128,
}

fn source_limits(limits: &ReaderLimits, reserved_scratch: usize) -> SourceLimits {
    SourceLimits {
        max_file_bytes: limits.max_file_bytes,
        max_rows: limits.max_rows,
        max_slots: limits.max_slots,
        max_path: limits.max_path,
        scratch_bytes: limits.scratch_bytes.saturating_sub(reserved_scratch),
    }
}

struct RowWriter<W> {
    inner: W,
    hash: blake3::Hasher,
    written: u64,
    ceiling: u64,
}

impl<W: Write> Write for RowWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.ceiling - self.written {
            return Err(io::Error::other("blueprint row section capacity"));
        }
        let count = self.inner.write(buf)?;
        self.hash.update(&buf[..count]);
        self.written += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_row(
    writer: &mut impl Write,
    row: &PolicyRow,
    encoding: Encoding,
) -> Result<(), PolicyDecodeError> {
    write_key(writer, &row.key)?;
    write_actions(writer, &row.actions)?;
    match encoding {
        Encoding::F32 => {
            for probability in &row.probabilities {
                writer.write_all(&probability.to_le_bytes())?;
            }
        }
        Encoding::U8 => {
            let bytes = quantize_f32(&row.probabilities).map_err(io::Error::other)?;
            writer.write_all(&bytes)?;
        }
    }
    writer.write_all(&[u8::from(row.undefined_average)])?;
    Ok(())
}

/// The source is checked as it is streamed to a sibling temporary file. The
/// destination becomes visible only after a complete independent reader pass.
/// Identical destinations are accepted; a different verified file is retained.
pub fn export(
    source: &Path,
    destination: &Path,
    options: &ExportOptions,
) -> Result<ExportReceipt, BlueprintError> {
    let start = std::time::Instant::now();
    let limits = options.limits;
    limits.validate()?;
    if options.buffer_bytes == 0 || options.buffer_bytes > limits.scratch_bytes / 4 {
        return Err(BlueprintError::Capacity("export buffer"));
    }
    let ceiling = limits
        .max_file_bytes
        .checked_sub(MAGIC.len() as u64 + FOOTER_BYTES)
        .ok_or(BlueprintError::Capacity("envelope"))?;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    let (metadata, digest) = {
        let mut output = BufWriter::with_capacity(options.buffer_bytes, staged.as_file_mut());
        output.write_all(MAGIC)?;
        let mut writer = RowWriter {
            inner: &mut output,
            hash: blake3::Hasher::new(),
            written: 0,
            ceiling,
        };
        let source = read_source(
            source,
            options.buckets,
            source_limits(&limits, options.buffer_bytes),
            |row| write_row(&mut writer, row, options.encoding),
        )?;
        if options
            .expected_source_digest
            .as_ref()
            .is_some_and(|expected| expected != &source.policy_digest)
        {
            return Err(BlueprintError::Incompatible("archived source digest"));
        }
        let rows_hash = writer.hash.finalize();
        let row_bytes = writer.written;
        let street_policy_ids = source.street_policy_ids().map(str::to_owned);
        let metadata = BlueprintMetadata {
            source,
            buckets: options.buckets,
            variant: options.variant.clone(),
            variant_fingerprint: options.variant_fingerprint.clone(),
            generation: options.generation.clone(),
            encoding: options.encoding,
            street_policy_ids,
            namespace: NAMESPACE.to_owned(),
            byte_order: "little-endian".to_owned(),
            seat_order: SEATS.to_owned(),
            fallback: FALLBACK.to_owned(),
        };
        metadata.validate()?;
        let json = serde_json::to_vec(&metadata)?;
        if json.len() > MAX_METADATA_BYTES || json.len() as u64 > ceiling - row_bytes {
            return Err(BlueprintError::Capacity("metadata"));
        }
        let metadata_len = json.len() as u64;
        let metadata_hash = blake3::hash(&json);
        output.write_all(&json)?;
        output.write_all(&metadata_len.to_le_bytes())?;
        output.write_all(rows_hash.as_bytes())?;
        output.write_all(metadata_hash.as_bytes())?;
        output.flush()?;
        (
            metadata,
            content_digest(rows_hash.as_bytes(), metadata_hash.as_bytes(), metadata_len),
        )
    };
    staged.as_file().sync_all()?;
    let verified = Blueprint::open(staged.path(), limits)?;
    if verified.metadata() != &metadata || verified.digest() != digest {
        return Err(BlueprintError::Invalid("staged blueprint identity"));
    }
    audit(source, &verified)?;
    let receipt = ExportReceipt {
        metadata,
        digest,
        file_bytes: verified.file_bytes(),
        index_bytes: verified.index_bytes(),
        elapsed_nanos: start.elapsed().as_nanos(),
    };
    drop(verified);
    if let Err(failure) = staged.persist_noclobber(destination) {
        if failure.error.kind() != io::ErrorKind::AlreadyExists {
            return Err(failure.error.into());
        }
        let installed = Blueprint::open(destination, limits)?;
        if installed.digest() != receipt.digest {
            return Err(BlueprintError::Invalid("existing blueprint differs"));
        }
    }
    Ok(receipt)
}

/// Fixed-size TV histogram reports upper bin edges, at most 1e-5 above the
/// corresponding exact nearest-rank percentiles. Memory is independent of rows.
const HISTOGRAM_STEPS: usize = 100_000;

#[derive(Clone, Debug, Serialize)]
pub struct WorstExample {
    pub key: DecisionKey,
    pub reference: Vec<f64>,
    pub decoded: Vec<f64>,
    pub tv: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct StreetAudit {
    pub rows: u64,
    pub undefined_average_rows: u64,
    pub max_absolute_error: f64,
    pub mean_tv: f64,
    pub p95_tv_upper: f64,
    pub p99_tv_upper: f64,
    pub max_tv: f64,
    pub rows_losing_support: u64,
    pub actions_losing_support: u64,
    pub removed_probability_mass: f64,
    pub worst_example: Option<WorstExample>,
}

#[derive(Debug, Serialize)]
pub struct AuditReceipt {
    pub encoding: Encoding,
    pub digest: String,
    pub source_digest: String,
    pub rows: u64,
    pub file_bytes: u64,
    pub index_bytes: usize,
    pub max_absolute_error: f64,
    pub streets: [StreetAudit; 4],
    pub histogram_resolution: f64,
    pub elapsed_nanos: u128,
}

struct RunningAudit {
    stats: StreetAudit,
    tv_sum: f64,
    histogram: Vec<u64>,
}

impl RunningAudit {
    fn new() -> Result<Self, BlueprintError> {
        let mut histogram = Vec::new();
        histogram
            .try_reserve_exact(HISTOGRAM_STEPS + 1)
            .map_err(|_| BlueprintError::Capacity("audit histogram"))?;
        histogram.resize(HISTOGRAM_STEPS + 1, 0);
        Ok(Self {
            stats: StreetAudit {
                rows: 0,
                undefined_average_rows: 0,
                max_absolute_error: 0.0,
                mean_tv: 0.0,
                p95_tv_upper: 0.0,
                p99_tv_upper: 0.0,
                max_tv: 0.0,
                rows_losing_support: 0,
                actions_losing_support: 0,
                removed_probability_mass: 0.0,
                worst_example: None,
            },
            tv_sum: 0.0,
            histogram,
        })
    }

    fn observe(&mut self, row: &PolicyRow, reference: Vec<f64>, decoded: Vec<f64>, tv: f64) {
        self.stats.rows += 1;
        self.stats.undefined_average_rows += u64::from(row.undefined_average);
        self.tv_sum += tv;
        let index = (tv * HISTOGRAM_STEPS as f64).ceil() as usize;
        self.histogram[index.min(HISTOGRAM_STEPS)] += 1;
        let mut lost = false;
        for (&before, &after) in reference.iter().zip(&decoded) {
            self.stats.max_absolute_error =
                self.stats.max_absolute_error.max((before - after).abs());
            if before > 0.0 && after == 0.0 {
                lost = true;
                self.stats.actions_losing_support += 1;
                self.stats.removed_probability_mass += before;
            }
        }
        self.stats.rows_losing_support += u64::from(lost);
        if self.stats.worst_example.is_none() || tv > self.stats.max_tv {
            self.stats.max_tv = tv;
            self.stats.worst_example = Some(WorstExample {
                key: row.key.clone(),
                reference,
                decoded,
                tv,
            });
        }
    }

    fn finish(mut self) -> StreetAudit {
        if self.stats.rows > 0 {
            self.stats.mean_tv = self.tv_sum / self.stats.rows as f64;
            let percentile = |percentage: u64| {
                let rank =
                    (u128::from(self.stats.rows) * u128::from(percentage)).div_ceil(100) as u64;
                let mut cumulative = 0;
                for (index, &count) in self.histogram.iter().enumerate() {
                    cumulative += count;
                    if cumulative >= rank {
                        return index as f64 / HISTOGRAM_STEPS as f64;
                    }
                }
                1.0
            };
            self.stats.p95_tv_upper = percentile(95);
            self.stats.p99_tv_upper = percentile(99);
        }
        self.stats
    }
}

/// Read every legacy source row and compare the corresponding canonical
/// blueprint row (including missing/extra records). Raw f32 bits are compared
/// separately from the independently normalized probability distribution.
pub fn audit(source: &Path, blueprint: &Blueprint) -> Result<AuditReceipt, BlueprintError> {
    let start = std::time::Instant::now();
    blueprint.revalidate_envelope()?;
    let limits = blueprint.limits();
    let histogram_bytes = 4 * (HISTOGRAM_STEPS + 1) * size_of::<u64>();
    if histogram_bytes > limits.scratch_bytes / 2 {
        return Err(BlueprintError::Capacity("audit histogram"));
    }
    let metadata = blueprint.metadata();
    let mut streets = [
        RunningAudit::new()?,
        RunningAudit::new()?,
        RunningAudit::new()?,
        RunningAudit::new()?,
    ];
    let mut index = 0;
    let actual = read_source(
        source,
        metadata.buckets,
        source_limits(limits, histogram_bytes + 8192),
        |row| {
            let other = blueprint.row_at_strict(index).map_err(io::Error::other)?;
            index += 1;
            if row.key != other.key
                || row.actions != other.actions
                || row.undefined_average != other.undefined_average
            {
                return Err(PolicyDecodeError::Invalid(
                    "blueprint key, actions or average marker differ",
                ));
            }
            match &other.probabilities {
                EncodedProbabilities::F32(values) => {
                    if !row
                        .probabilities
                        .iter()
                        .zip(values)
                        .all(|(a, b)| a.to_bits() == b.to_bits())
                    {
                        return Err(PolicyDecodeError::Invalid("blueprint f32 bits differ"));
                    }
                }
                EncodedProbabilities::U8(values) => {
                    let expected = quantize_f32(&row.probabilities).map_err(io::Error::other)?;
                    if *values != expected
                        || row
                            .probabilities
                            .iter()
                            .zip(values)
                            .any(|(&p, &byte)| p == 0.0 && byte != 0)
                    {
                        return Err(PolicyDecodeError::Invalid(
                            "blueprint byte allocation or zero support differs",
                        ));
                    }
                }
            }
            // Independent source normalization (widen before summing, in wire order).
            let mut sum = 0.0;
            for &probability in &row.probabilities {
                sum += f64::from(probability);
            }
            let reference: Vec<_> = row
                .probabilities
                .iter()
                .map(|&p| f64::from(p) / sum)
                .collect();
            let decoded = other.probabilities.decode().map_err(io::Error::other)?;
            if reference.len() != decoded.len() {
                return Err(PolicyDecodeError::Invalid("blueprint width"));
            }
            let tv = total_variation(&reference, &decoded);
            match metadata.encoding {
                Encoding::F32
                    if reference
                        .iter()
                        .zip(&decoded)
                        .any(|(a, b)| (a - b).abs() > 1e-12) =>
                {
                    return Err(PolicyDecodeError::Invalid("f32 normalized parity"));
                }
                Encoding::U8 if tv > decoded.len() as f64 / 510.0 + TV_TOLERANCE => {
                    return Err(PolicyDecodeError::Invalid("byte TV bound"));
                }
                _ => {}
            }
            streets[street_index(row.key.street)].observe(row, reference, decoded, tv);
            Ok(())
        },
    )?;
    if index != blueprint.row_count() || actual != metadata.source {
        return Err(BlueprintError::Invalid(
            "source provenance or row count differs",
        ));
    }
    let streets = streets.map(RunningAudit::finish);
    let max_absolute_error = streets
        .iter()
        .map(|s| s.max_absolute_error)
        .fold(0.0_f64, f64::max);
    Ok(AuditReceipt {
        encoding: metadata.encoding,
        digest: blueprint.digest().to_owned(),
        source_digest: actual.policy_digest,
        rows: actual.rows,
        file_bytes: blueprint.file_bytes(),
        index_bytes: blueprint.index_bytes(),
        max_absolute_error,
        streets,
        histogram_resolution: 1.0 / HISTOGRAM_STEPS as f64,
        elapsed_nanos: start.elapsed().as_nanos(),
    })
}
