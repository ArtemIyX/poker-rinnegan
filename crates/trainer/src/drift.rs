//! Bounded offline, full-precision comparison of canonical resident rows.
mod probes;
pub use probes::{ProbeCollector, ProbeReceipt, ProbeReport, compare_sidecars_weighted};

use std::{
    cmp::Ordering,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use rinnegan_abstraction::MAX_MENU_WIDTH;
use rinnegan_game::Action;
use rinnegan_store::{RegretFormat, RegretView, StoreError};
use serde::Serialize;

use crate::{
    DecisionKey, RunIdentity, RunLimits, TrainError,
    digest::{
        read_actions, read_array, read_identity, read_key_with_buckets, read_u64, write_actions,
        write_identity, write_key, write_u64,
    },
    map::street_index,
    micro_io::CodecError,
    resident::ResidentRun,
};

const MAGIC: &[u8] = b"RINNEGAN-DRIFT-ROWS-V1\0";
const TYPED_MAGIC: &[u8] = b"RINNEGAN-DRIFT-ROWS-V2\0";
const F32_TAG: u8 = 2;
const DISCOUNTED_TAG: u8 = 3;
const BUFFER_BYTES: usize = 64 << 10;
/// Charge both I/O buffers, four bounded decoded rows, hashers and summaries.
const FIXED_SCRATCH: usize = 256 << 10;

#[derive(Debug, thiserror::Error)]
pub enum DriftError {
    #[error("drift analysis: {0}")]
    Invalid(&'static str),
    #[error("drift analysis budget exceeded")]
    Capacity,
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Codec(#[from] CodecError),
    #[error(transparent)]
    Train(#[from] TrainError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Cfr(#[from] rinnegan_cfr::CfrError),
    #[error(transparent)]
    Policy(#[from] crate::policy::PolicyError),
}

#[derive(Clone, Debug, Serialize)]
pub struct SidecarReceipt {
    pub path: PathBuf,
    pub identity: RunIdentity,
    pub regret_format: RegretFormat,
    pub generation: u64,
    pub next_pass: u64,
    pub epoch_passes: u64,
    pub rows: u64,
    pub bytes: u64,
    pub checksum: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Header {
    identity: RunIdentity,
    format: RegretFormat,
    generation: u64,
    next_pass: u64,
    epoch_passes: u64,
    buckets: [u16; 3],
    rows: u64,
}

impl Header {
    fn write(self, writer: &mut impl Write) -> Result<(), DriftError> {
        writer.write_all(
            if matches!(self.format, RegretFormat::F32 | RegretFormat::DiscountedF64) {
                TYPED_MAGIC
            } else {
                MAGIC
            },
        )?;
        write_identity(writer, &self.identity)?;
        for count in [
            self.generation,
            self.next_pass,
            self.epoch_passes,
            self.rows,
        ] {
            write_u64(writer, count)?;
        }
        for bucket in self.buckets {
            writer.write_all(&bucket.to_le_bytes())?;
        }
        match self.format {
            RegretFormat::F64 => writer.write_all(&0u32.to_le_bytes())?,
            RegretFormat::I32 { units_per_chip } => {
                writer.write_all(&units_per_chip.to_le_bytes())?
            }
            RegretFormat::F32 => writer.write_all(&[F32_TAG])?,
            RegretFormat::DiscountedF64 => writer.write_all(&[DISCOUNTED_TAG])?,
        }
        Ok(())
    }

    fn read(reader: &mut impl Read) -> Result<Self, DriftError> {
        let mut magic = [0; MAGIC.len()];
        reader.read_exact(&mut magic)?;
        if magic != MAGIC && magic != TYPED_MAGIC {
            return Err(DriftError::Invalid("sidecar magic"));
        }
        let identity = read_identity(reader)?;
        let generation = read_u64(reader)?;
        let next_pass = read_u64(reader)?;
        let epoch_passes = read_u64(reader)?;
        let rows = read_u64(reader)?;
        let buckets = [
            u16::from_le_bytes(read_array(reader)?),
            u16::from_le_bytes(read_array(reader)?),
            u16::from_le_bytes(read_array(reader)?),
        ];
        let format = if magic == TYPED_MAGIC {
            match read_array::<1>(reader)?[0] {
                F32_TAG => RegretFormat::F32,
                DISCOUNTED_TAG => RegretFormat::DiscountedF64,
                _ => return Err(DriftError::Invalid("unknown sidecar regret type tag")),
            }
        } else {
            match u32::from_le_bytes(read_array(reader)?) {
                0 => RegretFormat::F64,
                units_per_chip => RegretFormat::I32 { units_per_chip },
            }
        };
        format.validate()?;
        if buckets.iter().any(|count| !(1..=256).contains(count))
            || !matches!(epoch_passes, 96 | 384)
            || generation.checked_mul(epoch_passes) != Some(next_pass)
            || next_pass > identity.stop_after_passes
        {
            return Err(DriftError::Invalid("sidecar schedule or bucket identity"));
        }
        Ok(Self {
            identity,
            format,
            generation,
            next_pass,
            epoch_passes,
            buckets,
            rows,
        })
    }

    fn receipt(self, path: &Path, bytes: u64, checksum: blake3::Hash) -> SidecarReceipt {
        SidecarReceipt {
            path: path.into(),
            identity: self.identity,
            regret_format: self.format,
            generation: self.generation,
            next_pass: self.next_pass,
            epoch_passes: self.epoch_passes,
            rows: self.rows,
            bytes,
            checksum: checksum.to_hex().to_string(),
        }
    }
}

struct BoundedWriter<W> {
    inner: W,
    hasher: blake3::Hasher,
    bytes: u64,
    maximum: u64,
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() as u64 > self.maximum.saturating_sub(self.bytes) {
            return Err(io::Error::other("drift sidecar disk budget exceeded"));
        }
        let written = self.inner.write(data)?;
        self.hasher.update(&data[..written]);
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct HashReader<R> {
    inner: R,
    hasher: blake3::Hasher,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(data)?;
        self.hasher.update(&data[..read]);
        Ok(read)
    }
}

/// Export one verified recovered resident run at a time. The caller admits
/// resident traversal scratch normally and reserves this additional analysis
/// scratch and disk allowance. No second resident table or row index is held.
pub fn export_sidecar(
    run: &ResidentRun,
    path: &Path,
    max_file_bytes: u64,
    scratch_bytes: usize,
) -> Result<SidecarReceipt, DriftError> {
    if scratch_bytes < FIXED_SCRATCH || max_file_bytes < 32 {
        return Err(DriftError::Capacity);
    }
    if !run.is_r1() {
        return Err(DriftError::Invalid("sidecar requires R1"));
    }
    let header = Header {
        identity: run.identity(),
        format: run.regret_format(),
        generation: run.generation(),
        next_pass: run.next_pass(),
        epoch_passes: run.epoch_passes(),
        buckets: run.buckets(),
        rows: run.store().row_count() as u64,
    };
    write_sidecar(header, path, max_file_bytes, |writer| {
        run.visit_typed_rows(|key, actions, regrets| write_row(writer, key, actions, regrets))
    })
}

fn write_row(
    mut writer: &mut dyn Write,
    key: &DecisionKey,
    actions: &[Action],
    regrets: RegretView<'_>,
) -> Result<(), DriftError> {
    write_key(&mut writer, key)?;
    write_actions(&mut writer, actions)?;
    match regrets {
        RegretView::F64(values) => {
            for value in values {
                if !value.is_finite() {
                    return Err(DriftError::Invalid("nonfinite regret"));
                }
                writer.write_all(&value.to_bits().to_le_bytes())?;
            }
        }
        RegretView::DiscountedF64 { .. } => {
            // Drift compares effective logical values at the committed epoch.
            for value in regrets.to_vec() {
                if !value.is_finite() {
                    return Err(DriftError::Invalid("nonfinite effective R2 regret"));
                }
                writer.write_all(&value.to_bits().to_le_bytes())?;
            }
        }
        RegretView::F32(values) => {
            for value in values {
                if !value.is_finite() {
                    return Err(DriftError::Invalid("nonfinite regret"));
                }
                writer.write_all(&value.to_bits().to_le_bytes())?;
            }
        }
        RegretView::I32 { units, .. } => {
            for unit in units {
                writer.write_all(&unit.to_le_bytes())?;
            }
        }
    }
    Ok(())
}

fn write_sidecar(
    header: Header,
    path: &Path,
    maximum: u64,
    write_rows: impl FnOnce(&mut dyn Write) -> Result<(), DriftError>,
) -> Result<SidecarReceipt, DriftError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let checksum = {
        let mut writer = BoundedWriter {
            inner: BufWriter::with_capacity(BUFFER_BYTES, temporary.as_file_mut()),
            hasher: blake3::Hasher::new(),
            bytes: 0,
            maximum: maximum.checked_sub(32).ok_or(DriftError::Capacity)?,
        };
        header.write(&mut writer)?;
        write_rows(&mut writer)?;
        let checksum = writer.hasher.finalize();
        writer.inner.write_all(checksum.as_bytes())?;
        writer.flush()?;
        checksum
    };
    temporary.as_file().sync_all()?;
    let bytes = temporary.as_file().metadata()?.len();
    // Independently decode and validate the staged content before publication.
    let mut reader = SidecarReader::open(temporary.path())?;
    if reader.header != header {
        return Err(DriftError::Invalid("sidecar header changed"));
    }
    while reader.next()?.is_some() {}
    if reader.finish()? != checksum {
        return Err(DriftError::Invalid("staged sidecar checksum"));
    }
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    Ok(header.receipt(path, bytes, checksum))
}

struct SidecarRow {
    key: DecisionKey,
    actions: Vec<Action>,
    regrets: [f64; MAX_MENU_WIDTH],
}

struct SidecarReader {
    reader: HashReader<BufReader<File>>,
    header: Header,
    remaining: u64,
    previous: Option<DecisionKey>,
    file_bytes: u64,
}

impl SidecarReader {
    fn open(path: &Path) -> Result<Self, DriftError> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(DriftError::Invalid("sidecar is not a regular file"));
        }
        let mut reader = HashReader {
            inner: BufReader::with_capacity(BUFFER_BYTES, file),
            hasher: blake3::Hasher::new(),
        };
        let header = Header::read(&mut reader)?;
        // Each record has a six-byte empty key, one-byte action count,
        // two nine-byte actions and at least eight raw regret bytes.
        if header.rows > metadata.len() / 33 {
            return Err(DriftError::Invalid("sidecar row count exceeds file length"));
        }
        Ok(Self {
            reader,
            header,
            remaining: header.rows,
            previous: None,
            file_bytes: metadata.len(),
        })
    }

    fn next(&mut self) -> Result<Option<SidecarRow>, DriftError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        let key =
            read_key_with_buckets(&mut self.reader, &RunLimits::default(), self.header.buckets)?;
        if self
            .previous
            .as_ref()
            .is_some_and(|previous| previous >= &key)
        {
            return Err(DriftError::Invalid("sidecar rows not strictly ordered"));
        }
        self.previous = Some(key.clone());
        let actions = read_actions(&mut self.reader)?;
        for (index, action) in actions.iter().enumerate() {
            if actions[..index].contains(action) {
                return Err(DriftError::Invalid("duplicate action"));
            }
        }
        let mut regrets = [0.0; MAX_MENU_WIDTH];
        for value in &mut regrets[..actions.len()] {
            *value = match self.header.format {
                RegretFormat::F64 | RegretFormat::DiscountedF64 => {
                    f64::from_bits(read_u64(&mut self.reader)?)
                }
                RegretFormat::F32 => f64::from(f32::from_le_bytes(read_array(&mut self.reader)?)),
                RegretFormat::I32 { units_per_chip } => {
                    let unit = i32::from_le_bytes(read_array(&mut self.reader)?);
                    f64::from(unit) / f64::from(units_per_chip)
                }
            };
            if !value.is_finite() {
                return Err(DriftError::Invalid("nonfinite sidecar regret"));
            }
        }
        self.remaining -= 1;
        Ok(Some(SidecarRow {
            key,
            actions,
            regrets,
        }))
    }

    fn finish(mut self) -> Result<blake3::Hash, DriftError> {
        if self.remaining != 0 {
            return Err(DriftError::Invalid("incomplete sidecar read"));
        }
        let checksum = self.reader.hasher.finalize();
        let footer = read_array::<32>(&mut self.reader.inner)?;
        if footer != *checksum.as_bytes() || self.reader.inner.read(&mut [0u8; 1])? != 0 {
            return Err(DriftError::Invalid("sidecar checksum or length"));
        }
        Ok(checksum)
    }
}

/// Independently reconstruct the exact current-v1 policy digest using the
/// verified reference sidecar's stored binary64 regrets and canonical order.
/// Counts come from the complete preceding merge and are checked while
/// re-reading. The sidecar checksum must still match that earlier merge.
fn verified_reference_policy_digest(
    path: &Path,
    expected_checksum: &str,
    counts: [u64; 4],
) -> Result<blake3::Hash, DriftError> {
    let mut reader = SidecarReader::open(path)?;
    if reader.header.format != RegretFormat::F64 {
        return Err(DriftError::Invalid(
            "reference probe requires f64 regret sidecar",
        ));
    }
    let mut writer = BoundedWriter {
        inner: io::sink(),
        hasher: blake3::Hasher::new(),
        bytes: 0,
        maximum: u64::MAX,
    };
    crate::policy::write_policy_header(
        &mut writer,
        &reader.header.identity,
        reader.header.next_pass,
        reader.header.rows,
        counts,
        reader.header.format,
    )?;
    let mut observed = [0u64; 4];
    while let Some(row) = reader.next()? {
        let count = &mut observed[street_index(row.key.street)];
        *count = count.checked_add(1).ok_or(DriftError::Capacity)?;
        crate::policy::write_policy_row(
            &mut writer,
            &row.key,
            &row.actions,
            RegretView::F64(&row.regrets[..row.actions.len()]),
        )?;
    }
    if observed != counts || reader.finish()?.to_hex().as_str() != expected_checksum {
        return Err(DriftError::Invalid(
            "reference sidecar changed during policy verification",
        ));
    }
    Ok(writer.hasher.finalize())
}

#[derive(Debug, Serialize)]
pub struct Distribution {
    pub count: usize,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

fn distribution(samples: &mut [f64]) -> Option<Distribution> {
    if samples.is_empty() {
        return None;
    }
    let mut mean = 0.0;
    for (index, &value) in samples.iter().enumerate() {
        mean += (value - mean) / (index + 1) as f64;
    }
    samples.sort_unstable_by(f64::total_cmp);
    // Exact nearest-rank percentiles. Use widened rank arithmetic.
    let percentile = |p: u128| {
        let rank = (samples.len() as u128 * p).div_ceil(100) as usize;
        samples[rank - 1]
    };
    Some(Distribution {
        count: samples.len(),
        mean,
        p50: percentile(50),
        p95: percentile(95),
        p99: percentile(99),
        max: samples[samples.len() - 1],
    })
}

#[derive(Debug, Default, Serialize)]
pub struct Coverage {
    pub intersection: u64,
    pub union: u64,
    pub reference_only: u64,
    pub candidate_only: u64,
}

#[derive(Debug, Serialize)]
pub struct GroupReport {
    pub street: usize,
    /// None represents the entire street; other entries split by exact width.
    pub action_width: Option<usize>,
    pub coverage: Coverage,
    pub sign_transitions: [[u64; 3]; 3],
    pub support_lost: u64,
    pub support_gained: u64,
    pub reference_mass_on_lost_actions: f64,
    pub reference_uniform_only: u64,
    pub candidate_uniform_only: u64,
    pub both_uniform: u64,
    pub top_action_changes: u64,
    pub signed_regret_mean_chips: Option<f64>,
    pub absolute_regret_error_chips: Option<Distribution>,
    pub policy_tv: Option<Distribution>,
    pub maximum_action_probability_error: Option<Distribution>,
    pub worst_tv_key: Option<DecisionKey>,
}

#[derive(Debug, Serialize)]
pub struct DriftReport {
    pub reference: SidecarReceipt,
    pub candidate: SidecarReceipt,
    pub coverage: Coverage,
    pub by_street_and_width: Vec<GroupReport>,
    pub reference_visit_weights_available: bool,
    pub fixed_probe_corpus_available: bool,
    pub analysis_peak_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeReport>,
}

#[derive(Default)]
struct Group {
    coverage: Coverage,
    signs: [[u64; 3]; 3],
    lost: u64,
    gained: u64,
    lost_mass: f64,
    reference_uniform: u64,
    candidate_uniform: u64,
    both_uniform: u64,
    top_changes: u64,
    mean_signed: f64,
    absolute: Vec<f64>,
    tv: Vec<f64>,
    max_prob_error: Vec<f64>,
    worst: Option<(f64, DecisionKey)>,
}

struct Budget {
    retained: usize,
    peak: usize,
    limit: usize,
}

impl Budget {
    fn new(limit: usize) -> Result<Self, DriftError> {
        if limit < FIXED_SCRATCH {
            return Err(DriftError::Capacity);
        }
        Ok(Self {
            retained: FIXED_SCRATCH,
            peak: FIXED_SCRATCH,
            limit,
        })
    }

    fn push<T>(&mut self, samples: &mut Vec<T>, value: T) -> Result<(), DriftError> {
        if samples.len() == samples.capacity() {
            let old = samples.capacity() * size_of::<T>();
            let target = samples
                .capacity()
                .max(512)
                .checked_mul(2)
                .ok_or(DriftError::Capacity)?;
            let requested = target
                .checked_mul(size_of::<T>())
                .ok_or(DriftError::Capacity)?;
            // Charge the old allocation and complete replacement simultaneously.
            if requested > self.limit.saturating_sub(self.retained) {
                return Err(DriftError::Capacity);
            }
            samples
                .try_reserve_exact(target - samples.len())
                .map_err(|_| DriftError::Capacity)?;
            let actual = samples
                .capacity()
                .checked_mul(size_of::<T>())
                .ok_or(DriftError::Capacity)?;
            let transient = self
                .retained
                .checked_add(actual)
                .ok_or(DriftError::Capacity)?;
            if transient > self.limit {
                return Err(DriftError::Capacity);
            }
            self.peak = self.peak.max(transient);
            self.retained = transient - old;
        }
        samples.push(value);
        Ok(())
    }
}

fn sign(value: f64) -> usize {
    if value < 0.0 {
        0
    } else if value == 0.0 {
        1
    } else {
        2
    }
}

fn top_action(values: &[f64]) -> usize {
    values.iter().enumerate().fold(
        0,
        |best, (index, &value)| {
            if value > values[best] { index } else { best }
        },
    )
}

struct Differences {
    errors: [f64; MAX_MENU_WIDTH],
    signs: [[u64; 3]; 3],
    lost: u64,
    gained: u64,
    lost_mass: f64,
    reference_uniform: bool,
    candidate_uniform: bool,
    top_changed: bool,
    tv: f64,
    max_prob_error: f64,
}

impl Differences {
    fn between(reference: &SidecarRow, candidate: &SidecarRow) -> Result<Self, DriftError> {
        if reference.actions != candidate.actions {
            return Err(DriftError::Invalid(
                "matched semantic key has incompatible ordered actions",
            ));
        }
        let width = reference.actions.len();
        Self::from_regrets(&reference.regrets[..width], &candidate.regrets[..width])
    }

    fn from_regrets(a: &[f64], b: &[f64]) -> Result<Self, DriftError> {
        let width = a.len();
        // Powers of two make decoded i32 regrets exact in f64; positive
        // sums remain exact, so this is the same integer regret matching.
        let p = rinnegan_cfr::full::regret_matching(a)?;
        let q = rinnegan_cfr::full::regret_matching(b)?;
        let mut result = Self {
            errors: [0.0; MAX_MENU_WIDTH],
            signs: [[0; 3]; 3],
            lost: 0,
            gained: 0,
            lost_mass: 0.0,
            reference_uniform: a.iter().all(|&value| value <= 0.0),
            candidate_uniform: b.iter().all(|&value| value <= 0.0),
            top_changed: top_action(&p) != top_action(&q),
            tv: 0.0,
            max_prob_error: 0.0,
        };
        for index in 0..width {
            let error = b[index] - a[index];
            if !error.is_finite() {
                return Err(DriftError::Invalid(
                    "nonfinite cross-format regret difference",
                ));
            }
            result.errors[index] = error;
            result.signs[sign(a[index])][sign(b[index])] += 1;
            if a[index] > 0.0 && b[index] <= 0.0 {
                result.lost += 1;
                result.lost_mass += p[index];
            }
            if a[index] <= 0.0 && b[index] > 0.0 {
                result.gained += 1;
            }
            let probability_error = (p[index] - q[index]).abs();
            result.tv += probability_error * 0.5;
            result.max_prob_error = result.max_prob_error.max(probability_error);
        }
        Ok(result)
    }
}

impl Group {
    fn record(
        &mut self,
        row: &SidecarRow,
        differences: Option<&Differences>,
        reference_only: bool,
        budget: &mut Budget,
    ) -> Result<(), DriftError> {
        self.coverage.union += 1;
        let Some(difference) = differences else {
            if reference_only {
                self.coverage.reference_only += 1;
            } else {
                self.coverage.candidate_only += 1;
            }
            return Ok(());
        };
        self.coverage.intersection += 1;
        for (old, counts) in self.signs.iter_mut().zip(difference.signs) {
            for (count, value) in old.iter_mut().zip(counts) {
                *count += value;
            }
        }
        self.lost += difference.lost;
        self.gained += difference.gained;
        self.lost_mass += difference.lost_mass;
        match (difference.reference_uniform, difference.candidate_uniform) {
            (true, false) => self.reference_uniform += 1,
            (false, true) => self.candidate_uniform += 1,
            (true, true) => self.both_uniform += 1,
            _ => {}
        }
        self.top_changes += u64::from(difference.top_changed);
        for &error in &difference.errors[..row.actions.len()] {
            let count = self.absolute.len() as f64;
            self.mean_signed = self.mean_signed * (count / (count + 1.0)) + error / (count + 1.0);
            if !self.mean_signed.is_finite() {
                return Err(DriftError::Invalid("nonfinite regret error mean"));
            }
            budget.push(&mut self.absolute, error.abs())?;
        }
        budget.push(&mut self.tv, difference.tv)?;
        budget.push(&mut self.max_prob_error, difference.max_prob_error)?;
        if self
            .worst
            .as_ref()
            .is_none_or(|(worst, _)| difference.tv > *worst)
        {
            self.worst = Some((difference.tv, row.key.clone()));
        }
        Ok(())
    }

    fn finish(mut self, street: usize, action_width: Option<usize>) -> GroupReport {
        GroupReport {
            street,
            action_width,
            coverage: self.coverage,
            sign_transitions: self.signs,
            support_lost: self.lost,
            support_gained: self.gained,
            reference_mass_on_lost_actions: self.lost_mass,
            reference_uniform_only: self.reference_uniform,
            candidate_uniform_only: self.candidate_uniform,
            both_uniform: self.both_uniform,
            top_action_changes: self.top_changes,
            signed_regret_mean_chips: (!self.absolute.is_empty()).then_some(self.mean_signed),
            absolute_regret_error_chips: distribution(&mut self.absolute),
            policy_tv: distribution(&mut self.tv),
            maximum_action_probability_error: distribution(&mut self.max_prob_error),
            worst_tv_key: self.worst.map(|(_, key)| key),
        }
    }
}

/// Merge canonical sidecars in semantic order. Exact distributions use
/// explicitly budgeted retained samples and refuse if scratch is exhausted.
/// Reference visit weights and independent probe coverage require separate
/// observations; their absence remains explicit in the report.
pub fn compare_sidecars(
    reference: &Path,
    candidate: &Path,
    scratch_bytes: usize,
) -> Result<DriftReport, DriftError> {
    let mut budget = Budget::new(scratch_bytes)?;
    let mut left = SidecarReader::open(reference)?;
    let mut right = SidecarReader::open(candidate)?;
    let a = left.header;
    let b = right.header;
    if a.identity.rules != b.identity.rules
        || a.identity.menu != b.identity.menu
        || a.identity.artifact != b.identity.artifact
        || a.epoch_passes != b.epoch_passes
        || a.next_pass != b.next_pass
        || a.buckets != b.buckets
    {
        return Err(DriftError::Invalid(
            "incompatible sidecar namespace or boundary",
        ));
    }
    const GROUPS: usize = MAX_MENU_WIDTH;
    // Per street: group zero includes all widths; groups 1.. are widths 2..5.
    let mut groups: [[Group; GROUPS]; 4] =
        std::array::from_fn(|_| std::array::from_fn(|_| Group::default()));
    let mut coverage = Coverage::default();
    let mut l = left.next()?;
    let mut r = right.next()?;
    while l.is_some() || r.is_some() {
        let order = match (&l, &r) {
            (Some(l), Some(r)) => l.key.cmp(&r.key),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => unreachable!(),
        };
        coverage.union += 1;
        let (row, difference) = match order {
            Ordering::Less => {
                coverage.reference_only += 1;
                (l.as_ref().expect("left row"), None)
            }
            Ordering::Greater => {
                coverage.candidate_only += 1;
                (r.as_ref().expect("right row"), None)
            }
            Ordering::Equal => {
                coverage.intersection += 1;
                let row = l.as_ref().expect("matched left row");
                (
                    row,
                    Some(Differences::between(
                        row,
                        r.as_ref().expect("matched right row"),
                    )?),
                )
            }
        };
        let street = street_index(row.key.street);
        let width = row.actions.len();
        for group in [0, width - 1] {
            groups[street][group].record(
                row,
                difference.as_ref(),
                order == Ordering::Less,
                &mut budget,
            )?;
        }
        if order != Ordering::Greater {
            l = left.next()?;
        }
        if order != Ordering::Less {
            r = right.next()?;
        }
    }
    let left_bytes = left.file_bytes;
    let right_bytes = right.file_bytes;
    let left_checksum = left.finish()?;
    let right_checksum = right.finish()?;
    let by_street_and_width = groups
        .into_iter()
        .enumerate()
        .flat_map(|(street, widths)| {
            widths
                .into_iter()
                .enumerate()
                .map(move |(group, data)| data.finish(street, (group != 0).then_some(group + 1)))
        })
        .collect();
    Ok(DriftReport {
        reference: a.receipt(reference, left_bytes, left_checksum),
        candidate: b.receipt(candidate, right_bytes, right_checksum),
        coverage,
        by_street_and_width,
        reference_visit_weights_available: false,
        fixed_probe_corpus_available: false,
        analysis_peak_bytes: budget.peak,
        probe: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rinnegan_game::{Seat, Street};

    fn key(bucket: u16) -> DecisionKey {
        DecisionKey {
            path: Vec::new(),
            street: Street::Preflop,
            actor: Seat::ORDER[0],
            bucket,
        }
    }

    fn header(format: RegretFormat) -> Header {
        Header {
            identity: RunIdentity {
                experiment: [1; 32],
                rules: [2; 32],
                menu: *rinnegan_abstraction::MenuId::SmallV1.digest().as_bytes(),
                artifact: [4; 32],
                seed: 17,
                stop_after_passes: 96,
            },
            format,
            generation: 1,
            next_pass: 96,
            epoch_passes: 96,
            buckets: [4; 3],
            rows: 3,
        }
    }

    #[test]
    fn exact_semantic_merge_and_distributions() {
        let directory = tempfile::tempdir().unwrap();
        let reference = directory.path().join("reference.rows");
        let candidate = directory.path().join("candidate.rows");
        let actions = [Action::Fold, Action::Call];
        let reference_rows = [(0, [2.0, 1.0]), (1, [0.0, 1.0]), (3, [-1.0, 0.0])];
        let candidate_rows = [(0, [1, 0]), (2, [0, 1]), (3, [0, 0])];
        write_sidecar(header(RegretFormat::F64), &reference, 1 << 20, |writer| {
            for (bucket, values) in reference_rows {
                write_row(writer, &key(bucket), &actions, RegretView::F64(&values))?;
            }
            Ok(())
        })
        .unwrap();
        write_sidecar(
            header(RegretFormat::I32 { units_per_chip: 1 }),
            &candidate,
            1 << 20,
            |writer| {
                for (bucket, units) in candidate_rows {
                    write_row(
                        writer,
                        &key(bucket),
                        &actions,
                        RegretView::I32 {
                            units: &units,
                            units_per_chip: 1,
                        },
                    )?;
                }
                Ok(())
            },
        )
        .unwrap();

        let report = compare_sidecars(&reference, &candidate, 1 << 20).unwrap();
        assert_eq!(report.coverage.intersection, 2);
        assert_eq!(report.coverage.union, 4);
        assert_eq!(report.coverage.reference_only, 1);
        assert_eq!(report.coverage.candidate_only, 1);
        let preflop = &report.by_street_and_width[0];
        let tv = preflop.policy_tv.as_ref().unwrap();
        assert!((tv.mean - 1.0 / 6.0).abs() < 1e-12);
        assert!((tv.p99 - 1.0 / 3.0).abs() < 1e-12);
        assert_eq!(preflop.support_lost, 1);
        assert_eq!(preflop.both_uniform, 1);
        assert_eq!(preflop.sign_transitions[2][1], 1);
        assert_eq!(preflop.worst_tv_key.as_ref(), Some(&key(0)));
        assert_eq!(preflop.signed_regret_mean_chips, Some(-0.25));
        assert_eq!(
            preflop.absolute_regret_error_chips.as_ref().unwrap().p99,
            1.0
        );
        assert!(matches!(
            compare_sidecars(&reference, &candidate, FIXED_SCRATCH),
            Err(DriftError::Capacity)
        ));
        assert!(!report.reference_visit_weights_available);

        use crate::{
            policy::{Lookup, LookupCategory},
            simulate::FrozenLineupVisit,
        };
        let probes = directory.path().join("reference.probes");
        let digest =
            verified_reference_policy_digest(&reference, &report.reference.checksum, [3, 0, 0, 0])
                .unwrap()
                .to_hex()
                .to_string();
        let mut collector = ProbeCollector::new(
            header(RegretFormat::F64).identity,
            96,
            [4; 3],
            &digest,
            19100017,
            0,
            3,
            1 << 20,
        )
        .unwrap();
        for (bucket, weight, category) in [
            (0, 3, LookupCategory::Exact),
            (1, 2, LookupCategory::Exact),
            (2, 1, LookupCategory::UnseenBucket),
            (3, 1, LookupCategory::Exact),
        ] {
            let lookup = Lookup {
                category,
                key: Some(key(bucket)),
                actions: actions.to_vec(),
                probabilities: vec![0.5; 2],
                policy_digest: digest.clone(),
            };
            for block in (0..weight).rev() {
                collector
                    .observe(&FrozenLineupVisit {
                        block,
                        focal_seat: Seat::ORDER[0],
                        actor: Seat::ORDER[0],
                        street: Street::Preflop,
                        lookup: &lookup,
                        ordinal: 0,
                        actor_draw: 1,
                    })
                    .unwrap();
            }
        }
        collector.publish(&probes, 1 << 20).unwrap();
        let weighted = compare_sidecars_weighted(&reference, &candidate, &probes, 1 << 20).unwrap();
        assert!(weighted.reference_visit_weights_available);
        let probe = &weighted.probe.unwrap().groups[0];
        let matched = probe.matched_weighted_tv.as_ref().unwrap();
        assert_eq!(matched.visits, 4);
        assert!((matched.mean - 0.25).abs() < 1e-12);
        assert!((matched.p99 - 1.0 / 3.0).abs() < 1e-12);
        assert_eq!(probe.reference_coverage, [6, 0, 1, 0]);
        assert_eq!(probe.candidate_coverage, [5, 0, 2, 0]);
        assert!((probe.all_probe_weighted_tv.as_ref().unwrap().mean - 2.5 / 7.0).abs() < 1e-12);
        assert!(!probe.adequately_sampled);

        // A valid-checksum sidecar from a different frozen policy with the
        // same experiment and boundary cannot supply reference visit weights.
        let mut wrong_probes = std::fs::read(&probes).unwrap();
        let correct = blake3::Hash::from_hex(&digest).unwrap();
        let offset = wrong_probes
            .windows(32)
            .position(|bytes| bytes == correct.as_bytes())
            .unwrap();
        wrong_probes[offset..offset + 32].copy_from_slice(blake3::hash(b"wrong policy").as_bytes());
        let footer = wrong_probes.len() - 32;
        let checksum = blake3::hash(&wrong_probes[..footer]);
        wrong_probes[footer..].copy_from_slice(checksum.as_bytes());
        let wrong_path = directory.path().join("wrong.probes");
        std::fs::write(&wrong_path, wrong_probes).unwrap();
        assert!(matches!(
            compare_sidecars_weighted(&reference, &candidate, &wrong_path, 1 << 20),
            Err(DriftError::Invalid(
                "probe source policy digest differs from reference sidecar policy"
            ))
        ));

        let mut bytes = std::fs::read(&candidate).unwrap();
        let end = bytes.len() - 1;
        bytes[end] ^= 1;
        std::fs::write(&candidate, bytes).unwrap();
        assert!(compare_sidecars(&reference, &candidate, 1 << 20).is_err());
    }
}
