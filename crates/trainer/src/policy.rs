//! Bounded immutable micro current-policy export and independent lookup.
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    mem::size_of,
    path::{Path, PathBuf},
};

use rinnegan_abstraction::{
    MAX_MENU_WIDTH, MenuId,
    artifact::{ArtifactError, VerifiedArtifact},
    cache::AssignmentCache,
};
use rinnegan_cfr::{CfrError, full::regret_matching};
use rinnegan_game::{
    Action, ActionError, HandContext, ObservationError, PublicEvent, PublicState, Street,
    ValidatedRules, apply, legal_actions, observe_actor, reveal_next,
};
use rinnegan_store::{RegretFormat, RegretView};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    DecisionKey, PathEdge, RunIdentity, RunLimits, SerialRun, TrainError, adapter,
    aggregate::{AggregateMeta, AggregateReader, AggregateRow},
    average::{AverageRow, PreflopAverage},
    digest::{
        read_actions, read_identity, read_key_with_buckets, write_actions, write_identity,
        write_key,
    },
    micro_io::CodecError,
    resident::ResidentRun,
};

const MAGIC: &[u8; 8] = b"RNGPOL01";
const INTEGER_MAGIC: &[u8; 8] = b"RNGPOL02";
const F32_STORAGE_MAGIC: &[u8; 8] = b"RNGPOL03";
const AVERAGED_MAGIC: &[u8; 8] = b"RNGPOL04";
const R2_STORAGE_MAGIC: &[u8; 8] = b"RNGPOL05";
const R2_STORAGE_PROVENANCE: &[u8] = b"f64-le/lazy-linear-k-over-t-v1/adjacent-pair-v1";
const AVERAGED_CONTRACT: &[u8] = b"average-export-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-and-undefined-v1";
pub const CURRENT_POLICY_ID: &str = "current-v1";
pub const PREFLOP_POLICY_ID: &str = "pf-sampled-v1";
pub const SNAPSHOT_POLICY_ID: &str = "snapshot-v1";
const F32_STORAGE_PROVENANCE: &[u8] = b"f32-le/f32-epoch-add-v1/adjacent-pair-v1";
const INTEGER_PROVENANCE: &[u8] = b"i32-le/ties-even/epoch-sum-v1/adjacent-pair-v1";
// Includes immutable policy, layout, fixed seat order, and fallback identities.
const CONTRACT: &[u8] =
    b"current-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-v1";
pub const POLICY_MASS_TOLERANCE: f64 = 1e-6;

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("policy I/O: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Codec(#[from] CodecError),
    #[error(transparent)]
    Train(#[from] TrainError),
    #[error(transparent)]
    Game(#[from] ActionError),
    #[error(transparent)]
    Observation(#[from] ObservationError),
    #[error(transparent)]
    Menu(#[from] rinnegan_abstraction::MenuError),
    #[error(transparent)]
    CardArtifact(#[from] ArtifactError),
    #[error(transparent)]
    Cfr(#[from] CfrError),
    #[error("incompatible policy: {0}")]
    Incompatible(&'static str),
    #[error("off-tree legal action {0:?}")]
    OffTree(Action),
    #[error("invalid policy data: {0}")]
    Invalid(&'static str),
    #[error("policy capacity exceeded")]
    Capacity,
}

impl From<rinnegan_store::StoreError> for PolicyError {
    fn from(error: rinnegan_store::StoreError) -> Self {
        Self::Train(TrainError::Store(error))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AveragePolicyMode {
    PreflopOnly,
    PostflopOnly,
    Combined,
}

impl AveragePolicyMode {
    pub const fn id(self) -> &'static str {
        match self {
            Self::PreflopOnly => PREFLOP_POLICY_ID,
            Self::PostflopOnly => SNAPSHOT_POLICY_ID,
            Self::Combined => "combined-v1",
        }
    }

    pub const fn has_preflop(self) -> bool {
        matches!(self, Self::PreflopOnly | Self::Combined)
    }

    pub const fn has_postflop(self) -> bool {
        matches!(self, Self::PostflopOnly | Self::Combined)
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            PREFLOP_POLICY_ID => Some(Self::PreflopOnly),
            SNAPSHOT_POLICY_ID => Some(Self::PostflopOnly),
            "combined-v1" => Some(Self::Combined),
            _ => None,
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::PreflopOnly => 1,
            Self::PostflopOnly => 2,
            Self::Combined => 3,
        }
    }

    fn street_codes(self) -> [u8; 4] {
        let post = if self.has_postflop() { 2 } else { 0 };
        [u8::from(self.has_preflop()), post, post, post]
    }

    pub fn street_policy_ids(self) -> [&'static str; 4] {
        let post = if self.has_postflop() {
            SNAPSHOT_POLICY_ID
        } else {
            CURRENT_POLICY_ID
        };
        [
            if self.has_preflop() {
                PREFLOP_POLICY_ID
            } else {
                CURRENT_POLICY_ID
            },
            post,
            post,
            post,
        ]
    }
}

/// Independently versioned provenance. Source digests identify immutable
/// contributions and exclude physical checkpoint cadence from policy identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AveragePolicyProvenance {
    pub mode: AveragePolicyMode,
    pub window_start: u64,
    pub warmup_end: u64,
    pub first_boundary: u64,
    pub interval: u64,
    pub sample_count: u64,
    pub completed_samples: u64,
    pub parent_digest: Option<[u8; 32]>,
    pub preflop_digest: Option<[u8; 32]>,
    pub postflop_digest: Option<[u8; 32]>,
}

impl AveragePolicyProvenance {
    fn validate(&self, source_boundary: u64) -> Result<(), PolicyError> {
        if self.interval == 0
            || self.warmup_end < self.window_start
            || self.completed_samples == 0
            || self.completed_samples > self.sample_count
            || self.first_boundary <= self.window_start
            || self.first_boundary <= self.warmup_end
            || self.preflop_digest.is_some() != self.mode.has_preflop()
            || self.postflop_digest.is_some() != self.mode.has_postflop()
            || (self.window_start != 0 && self.parent_digest.is_none())
        {
            return Err(PolicyError::Invalid("average policy provenance"));
        }
        let last = self
            .interval
            .checked_mul(self.sample_count - 1)
            .and_then(|offset| self.first_boundary.checked_add(offset))
            .ok_or(PolicyError::Capacity)?;
        let completed = self.first_boundary + (self.completed_samples - 1) * self.interval;
        if completed > source_boundary
            || (completed != last && source_boundary >= completed + self.interval)
        {
            return Err(PolicyError::Invalid("average policy completed boundary"));
        }
        Ok(())
    }

    fn write(&self, writer: &mut dyn Write) -> Result<(), PolicyError> {
        writer.write_all(&[self.mode.code()])?;
        writer.write_all(&self.mode.street_codes())?;
        for value in [
            self.window_start,
            self.warmup_end,
            self.first_boundary,
            self.interval,
            self.sample_count,
            self.completed_samples,
        ] {
            writer.write_all(&value.to_le_bytes())?;
        }
        for digest in [
            self.parent_digest,
            self.preflop_digest,
            self.postflop_digest,
        ] {
            writer.write_all(&[u8::from(digest.is_some())])?;
            if let Some(digest) = digest {
                writer.write_all(&digest)?;
            }
        }
        Ok(())
    }

    fn read(reader: &mut impl Read, boundary: u64) -> Result<Self, PolicyError> {
        let mode = match read_byte(reader)? {
            1 => AveragePolicyMode::PreflopOnly,
            2 => AveragePolicyMode::PostflopOnly,
            3 => AveragePolicyMode::Combined,
            _ => return Err(PolicyError::Invalid("average policy mode")),
        };
        let mut streets = [0; 4];
        reader.read_exact(&mut streets)?;
        if streets != mode.street_codes() {
            return Err(PolicyError::Invalid("average policy street sources"));
        }
        let result = Self {
            mode,
            window_start: read_u64(reader)?,
            warmup_end: read_u64(reader)?,
            first_boundary: read_u64(reader)?,
            interval: read_u64(reader)?,
            sample_count: read_u64(reader)?,
            completed_samples: read_u64(reader)?,
            parent_digest: read_optional_digest(reader)?,
            preflop_digest: read_optional_digest(reader)?,
            postflop_digest: read_optional_digest(reader)?,
        };
        result.validate(boundary)?;
        Ok(result)
    }
}

fn read_byte(reader: &mut impl Read) -> Result<u8, PolicyError> {
    let mut byte = [0];
    reader.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn read_optional_digest(reader: &mut impl Read) -> Result<Option<[u8; 32]>, PolicyError> {
    match read_byte(reader)? {
        0 => Ok(None),
        1 => {
            let mut digest = [0; 32];
            reader.read_exact(&mut digest)?;
            Ok(Some(digest))
        }
        _ => Err(PolicyError::Invalid("average policy digest presence")),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PolicyReceipt {
    pub path: PathBuf,
    pub next_pass: u64,
    pub rows: u64,
    pub policy_digest: String,
    pub file_checksum: String,
    pub rows_by_street: [u64; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regret_format: Option<RegretFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub averaging: Option<AveragePolicyProvenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub street_policy_ids: Option<[&'static str; 4]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PolicyRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub probabilities: Vec<f32>,
    pub undefined_average: bool,
}

impl PolicyRow {
    fn lookup_category(&self) -> LookupCategory {
        if self.undefined_average {
            LookupCategory::UndefinedAverage
        } else {
            LookupCategory::Exact
        }
    }
}

fn read_undefined(
    reader: &mut impl Read,
    key: &DecisionKey,
    probabilities: &[f32],
    mode: AveragePolicyMode,
) -> Result<bool, PolicyError> {
    match read_byte(reader)? {
        0 => Ok(false),
        1 if mode.has_preflop()
            && key.street == Street::Preflop
            && probabilities
                .iter()
                .all(|p| p.to_bits() == (1.0_f32 / probabilities.len() as f32).to_bits()) =>
        {
            Ok(true)
        }
        _ => Err(PolicyError::Invalid(
            "undefined-average row marker or fallback",
        )),
    }
}

/// Verified immutable inference representation. Sorted records support exact
/// lookup and distinguish a missing decision path from a missing bucket.
#[derive(Debug)]
pub struct Policy {
    identity: RunIdentity,
    limits: RunLimits,
    buckets: [u16; 3],
    source_boundary: u64,
    regret_format: RegretFormat,
    rows: Vec<PolicyRow>,
    rows_by_street: [u64; 4],
    policy_digest: String,
    averaging: Option<AveragePolicyProvenance>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum LookupCategory {
    Exact,
    UnseenHistory,
    UnseenBucket,
    UndefinedAverage,
    Forced,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lookup {
    pub category: LookupCategory,
    pub key: Option<DecisionKey>,
    pub actions: Vec<Action>,
    pub probabilities: Vec<f32>,
    pub policy_digest: String,
}

struct HashWriter<W> {
    inner: W,
    hasher: blake3::Hasher,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct HashReader<R> {
    inner: R,
    hasher: blake3::Hasher,
    position: usize,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(bytes)?;
        self.hasher.update(&bytes[..read]);
        self.position += read;
        Ok(read)
    }
}

fn read_u64(reader: &mut impl Read) -> Result<u64, PolicyError> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_u32(reader: &mut impl Read) -> Result<u32, PolicyError> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

use crate::map::street_index;

fn validate_probability_row(row: &[f32]) -> Result<(), PolicyError> {
    let sum: f64 = row.iter().map(|&p| f64::from(p)).sum();
    if !(2..=MAX_MENU_WIDTH).contains(&row.len())
        || row
            .iter()
            .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        || (sum - 1.0).abs() > POLICY_MASS_TOLERANCE
    {
        return Err(PolicyError::Invalid("probability width, mass or value"));
    }
    Ok(())
}

pub fn current_probabilities(regrets: &[f64]) -> Result<Vec<f32>, PolicyError> {
    let probabilities: Vec<_> = regret_matching(regrets)?
        .into_iter()
        .map(|probability| probability as f32)
        .collect();
    validate_probability_row(&probabilities)?;
    Ok(probabilities)
}

fn row_count_by_street(run: &SerialRun) -> Result<[u64; 4], PolicyError> {
    let mut counts = [0_u64; 4];
    for key in run.rows.keys() {
        let count = &mut counts[street_index(key.street)];
        *count = count.checked_add(1).ok_or(PolicyError::Capacity)?;
    }
    Ok(counts)
}

fn check_identity(identity: &RunIdentity) -> Result<(), PolicyError> {
    if identity.menu != *MenuId::SmallV1.digest().as_bytes() {
        return Err(PolicyError::Incompatible("menu identity"));
    }
    if identity.stop_after_passes == 0 {
        return Err(PolicyError::Invalid("source schedule"));
    }
    Ok(())
}

/// Compare an already installed regular file with the staged export in fixed
/// buffers. Never open symlinks or special files as idempotent destinations.
fn identical_export(staged: &Path, installed: &Path) -> Result<bool, PolicyError> {
    let metadata = std::fs::symlink_metadata(installed)?;
    if !metadata.file_type().is_file() {
        return Ok(false);
    }
    let mut staged = File::open(staged)?;
    let mut installed = File::open(installed)?;
    let mut remaining = staged.metadata()?.len();
    if installed.metadata()?.len() != remaining {
        return Ok(false);
    }
    let mut left = [0; 8192];
    let mut right = [0; 8192];
    while remaining != 0 {
        let n = remaining.min(left.len() as u64) as usize;
        staged.read_exact(&mut left[..n])?;
        installed.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    Ok(staged.read(&mut left[..1])? == 0 && installed.read(&mut right[..1])? == 0)
}

/// Emit only ordered actions and current f32 probabilities. Binary64 regret
/// data never enters the export. Publication is atomic without replacement.
/// An identical existing regular file is an idempotent success.
pub fn export_policy(path: &Path, run: &SerialRun) -> Result<PolicyReceipt, PolicyError> {
    run.validate_run()?;
    let counts = row_count_by_street(run)?;
    let rows = u64::try_from(run.rows.len()).map_err(|_| PolicyError::Capacity)?;
    export_ordered(
        path,
        &run.identity,
        &run.limits,
        run.next_pass,
        rows,
        counts,
        [4; 3],
        RegretFormat::F64,
        None,
        |writer| {
            for (key, row) in &run.rows {
                write_policy_row(writer, key, &row.actions, RegretView::F64(&row.regrets))?;
            }
            Ok(())
        },
    )
}

/// Stream the existing policy format directly from the committed resident
/// store. The policy's bytes are identical to the serial reference export.
pub fn export_resident_policy(
    path: &Path,
    run: &ResidentRun,
) -> Result<PolicyReceipt, PolicyError> {
    let rows = u64::try_from(run.store().row_count()).map_err(|_| PolicyError::Capacity)?;
    let counts = run.counters().streets.map(|counter| counter.new_rows);
    if checked_sum(counts)? != rows {
        return Err(PolicyError::Invalid("resident policy row counts"));
    }
    export_ordered(
        path,
        &run.identity(),
        &run.limits(),
        run.next_pass(),
        rows,
        counts,
        run.buckets(),
        run.regret_format(),
        None,
        |writer| {
            run.visit_typed_rows(|key, actions, regrets| {
                write_policy_row(writer, key, actions, regrets)
            })
        },
    )
}

/// Stream the selected averaged and unchanged current-policy streets in one
/// canonical merge. Unknown preflop rows from the resident table carry an
/// explicit undefined marker; snapshot-only unseen rows remain absent.
pub fn export_averaged_resident_policy(
    path: &Path,
    run: &ResidentRun,
    provenance: &AveragePolicyProvenance,
    preflop: Option<&PreflopAverage>,
    postflop: Option<(&Path, &AggregateMeta)>,
    merge_budget: usize,
    average_budget: usize,
) -> Result<PolicyReceipt, PolicyError> {
    provenance.validate(run.next_pass())?;
    if !run.learning_variant().is_r1()
        || run.regret_format() != RegretFormat::F64
        || preflop.is_some() != provenance.mode.has_preflop()
        || postflop.is_some() != provenance.mode.has_postflop()
    {
        return Err(PolicyError::Incompatible(
            "averaging source mode or regret format",
        ));
    }
    let mut counts = run.counters().streets.map(|counter| counter.new_rows);
    let preflop_rows = preflop.map_or(&[][..], PreflopAverage::rows);
    if let Some(preflop) = preflop {
        if preflop.completed_sweeps() != provenance.completed_samples {
            return Err(PolicyError::Invalid("preflop sweep count"));
        }
        let mut checksum = HashWriter {
            inner: io::sink(),
            hasher: blake3::Hasher::new(),
        };
        preflop.write(&mut checksum)?;
        if provenance.preflop_digest != Some(*checksum.hasher.finalize().as_bytes()) {
            return Err(PolicyError::Invalid("preflop average digest"));
        }
        // The preflop union includes both known undefined rows and reached
        // averaging-only rows. Count without allocating a second index.
        counts[0] = u64::try_from(preflop_rows.len()).map_err(|_| PolicyError::Capacity)?;
        run.visit_typed_rows::<PolicyError>(|key, _, _| {
            if key.street == Street::Preflop
                && preflop_rows
                    .binary_search_by(|row| row.key.cmp(key))
                    .is_err()
            {
                counts[0] = counts[0].checked_add(1).ok_or(PolicyError::Capacity)?;
            }
            Ok(())
        })?;
    }
    if let Some((_, meta)) = postflop {
        if meta.identity != run.identity()
            || meta.buckets != run.buckets()
            || meta.boundaries.len() as u64 != provenance.completed_samples
            || meta.rows_by_street[0] != 0
            || provenance
                .postflop_digest
                .map(blake3::Hash::from)
                .map(|hash| hash.to_hex().to_string())
                .as_deref()
                != Some(meta.checksum.as_str())
            || meta.boundaries.iter().enumerate().any(|(index, boundary)| {
                *boundary != provenance.first_boundary + index as u64 * provenance.interval
            })
        {
            return Err(PolicyError::Invalid(
                "snapshot aggregate identity or schedule",
            ));
        }
        counts[1..].copy_from_slice(&meta.rows_by_street[1..]);
    }
    let total = checked_sum(counts)?;
    export_ordered(
        path,
        &run.identity(),
        &run.limits(),
        run.next_pass(),
        total,
        counts,
        run.buckets(),
        RegretFormat::F64,
        Some((provenance, average_budget)),
        |writer| {
            let post = postflop
                .map(|(path, meta)| AggregateReader::open(path, meta, merge_budget))
                .transpose()?;
            let mut rows = AverageRows::new(preflop_rows, post, provenance.completed_samples)?;
            run.visit_typed_rows::<PolicyError>(|key, actions, regrets| {
                while rows.next_key().is_some_and(|next| next < key) {
                    rows.write_next(writer)?;
                }
                if rows.next_key() == Some(key) {
                    if rows.next_actions() != Some(actions) {
                        return Err(PolicyError::Invalid("average row action layout"));
                    }
                    rows.write_next(writer)?;
                } else if key.street == Street::Preflop && provenance.mode.has_preflop() {
                    let uniform = vec![1.0 / actions.len() as f64; actions.len()];
                    write_averaged_row(writer, key, actions, &uniform, true)?;
                } else if key.street == Street::Preflop || !provenance.mode.has_postflop() {
                    write_policy_row(writer, key, actions, regrets)?;
                    writer.write_all(&[0])?;
                }
                Ok(())
            })?;
            while rows.next_key().is_some() {
                rows.write_next(writer)?;
            }
            Ok(())
        },
    )
}

/// At most one postflop row and a borrowed preflop iterator are retained.
struct AverageRows<'a> {
    preflop: std::iter::Peekable<std::slice::Iter<'a, AverageRow>>,
    postflop: Option<AggregateReader>,
    post_row: Option<AggregateRow>,
    samples: u64,
}

impl<'a> AverageRows<'a> {
    fn new(
        preflop: &'a [AverageRow],
        mut postflop: Option<AggregateReader>,
        samples: u64,
    ) -> Result<Self, PolicyError> {
        let post_row = postflop
            .as_mut()
            .map(AggregateReader::next_row)
            .transpose()?
            .flatten();
        Ok(Self {
            preflop: preflop.iter().peekable(),
            postflop,
            post_row,
            samples,
        })
    }

    fn next_is_preflop(&mut self) -> bool {
        self.preflop
            .peek()
            .is_some_and(|pre| self.post_row.as_ref().is_none_or(|post| pre.key < post.key))
    }

    fn next_key(&mut self) -> Option<&DecisionKey> {
        if self.next_is_preflop() {
            self.preflop.peek().map(|row| &row.key)
        } else {
            self.post_row.as_ref().map(|row| &row.key)
        }
    }

    fn next_actions(&mut self) -> Option<&[Action]> {
        if self.next_is_preflop() {
            self.preflop.peek().map(|row| row.actions.as_slice())
        } else {
            self.post_row.as_ref().map(|row| row.actions.as_slice())
        }
    }

    fn write_next(&mut self, writer: &mut dyn Write) -> Result<(), PolicyError> {
        if self.next_is_preflop() {
            let row = self
                .preflop
                .next()
                .ok_or(PolicyError::Invalid("missing average row"))?;
            write_averaged_row(writer, &row.key, &row.actions, &row.probabilities(), false)?;
        } else {
            let row = self
                .post_row
                .take()
                .ok_or(PolicyError::Invalid("missing snapshot row"))?;
            write_averaged_row(
                writer,
                &row.key,
                &row.actions,
                &row.probabilities(self.samples)?,
                false,
            )?;
            self.post_row = self
                .postflop
                .as_mut()
                .map(AggregateReader::next_row)
                .transpose()?
                .flatten();
        }
        Ok(())
    }
}

fn write_averaged_row(
    mut writer: &mut dyn Write,
    key: &DecisionKey,
    actions: &[Action],
    probabilities: &[f64],
    undefined: bool,
) -> Result<(), PolicyError> {
    let mass: f64 = probabilities.iter().sum();
    if probabilities.len() != actions.len()
        || probabilities
            .iter()
            .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        || (mass - 1.0).abs() > 1e-12
    {
        return Err(PolicyError::Invalid("average probability row"));
    }
    let encoded = probabilities.iter().map(|&p| p as f32).collect::<Vec<_>>();
    validate_probability_row(&encoded)?;
    write_key(&mut writer, key)?;
    write_actions(&mut writer, actions)?;
    for probability in encoded {
        writer.write_all(&probability.to_bits().to_le_bytes())?;
    }
    writer.write_all(&[u8::from(undefined)])?;
    Ok(())
}

pub(crate) fn write_policy_row(
    mut writer: &mut dyn Write,
    key: &DecisionKey,
    actions: &[Action],
    regrets: RegretView<'_>,
) -> Result<(), PolicyError> {
    write_key(&mut writer, key)?;
    write_actions(&mut writer, actions)?;
    let probabilities: Vec<_> = crate::serial::regret_policy(regrets)?
        .into_iter()
        .map(|p| p as f32)
        .collect();
    validate_probability_row(&probabilities)?;
    for probability in probabilities {
        writer.write_all(&probability.to_bits().to_le_bytes())?;
    }
    Ok(())
}

/// Canonical digest preimage shared by policy export and verified drift
/// analysis. The policy digest excludes the trailing checksum bytes.
pub(crate) fn write_policy_header(
    mut writer: &mut dyn Write,
    identity: &RunIdentity,
    next_pass: u64,
    rows: u64,
    counts: [u64; 4],
    regret_format: RegretFormat,
) -> Result<(), PolicyError> {
    check_identity(identity)?;
    match regret_format {
        RegretFormat::F64 => {
            writer.write_all(MAGIC)?;
            writer.write_all(CONTRACT)?;
        }
        RegretFormat::DiscountedF64 => {
            writer.write_all(R2_STORAGE_MAGIC)?;
            writer.write_all(CONTRACT)?;
            writer.write_all(R2_STORAGE_PROVENANCE)?;
        }
        RegretFormat::F32 => {
            writer.write_all(F32_STORAGE_MAGIC)?;
            writer.write_all(CONTRACT)?;
            writer.write_all(F32_STORAGE_PROVENANCE)?;
        }
        RegretFormat::I32 { units_per_chip } => {
            regret_format.validate()?;
            writer.write_all(INTEGER_MAGIC)?;
            writer.write_all(CONTRACT)?;
            writer.write_all(INTEGER_PROVENANCE)?;
            writer.write_all(&units_per_chip.to_le_bytes())?;
        }
    }
    write_identity(&mut writer, identity)?;
    writer.write_all(&next_pass.to_le_bytes())?;
    writer.write_all(&rows.to_le_bytes())?;
    for count in counts {
        writer.write_all(&count.to_le_bytes())?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // Explicit verified export contract.
fn export_ordered(
    path: &Path,
    identity: &RunIdentity,
    limits: &RunLimits,
    next_pass: u64,
    rows: u64,
    counts: [u64; 4],
    buckets: [u16; 3],
    regret_format: RegretFormat,
    averaging: Option<(&AveragePolicyProvenance, usize)>,
    write_rows: impl FnOnce(&mut dyn Write) -> Result<(), PolicyError>,
) -> Result<PolicyReceipt, PolicyError> {
    check_identity(identity)?;
    let (averaging, average_budget) =
        averaging.map_or((None, 0), |(source, grant)| (Some(source), grant));
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let (digest, checksum) = {
        let mut writer = HashWriter {
            inner: BufWriter::new(file.as_file_mut()),
            hasher: blake3::Hasher::new(),
        };
        if let Some(averaging) = averaging {
            averaging.validate(next_pass)?;
            writer.write_all(AVERAGED_MAGIC)?;
            writer.write_all(AVERAGED_CONTRACT)?;
            write_identity(&mut writer, identity)?;
            writer.write_all(&next_pass.to_le_bytes())?;
            averaging.write(&mut writer)?;
            writer.write_all(&rows.to_le_bytes())?;
            for count in counts {
                writer.write_all(&count.to_le_bytes())?;
            }
        } else {
            write_policy_header(
                &mut writer,
                identity,
                next_pass,
                rows,
                counts,
                regret_format,
            )?;
        }
        write_rows(&mut writer)?;
        let digest = writer.hasher.finalize();
        // Footer is the digest of all preceding bytes. File checksum includes
        // the footer and is kept separately from logical policy identity.
        writer.write_all(digest.as_bytes())?;
        writer.flush()?;
        (digest, writer.hasher.finalize())
    };
    file.as_file().sync_all()?;
    // Verify staged bytes and immutable row invariants before publication.
    let verified = decode_policy(
        file.path(),
        identity,
        limits,
        false,
        buckets,
        average_budget,
    )?;
    if verified.source_boundary != next_pass
        || verified.policy_digest != digest.to_hex().as_str()
        || verified.regret_format != regret_format
        || verified.averaging.as_ref() != averaging
    {
        return Err(PolicyError::Invalid("staged export identity"));
    }
    if let Err(error) = file.persist_noclobber(path) {
        if error.error.kind() != io::ErrorKind::AlreadyExists {
            return Err(PolicyError::Io(error.error));
        }
        if !identical_export(error.file.path(), path)? {
            return Err(PolicyError::Invalid(
                "existing policy output differs or is not a regular file",
            ));
        }
    }
    Ok(PolicyReceipt {
        path: path.to_path_buf(),
        next_pass,
        rows,
        policy_digest: digest.to_hex().to_string(),
        file_checksum: checksum.to_hex().to_string(),
        rows_by_street: counts,
        regret_format: (regret_format != RegretFormat::F64).then_some(regret_format),
        averaging: averaging.cloned(),
        street_policy_ids: averaging.map(|source| source.mode.street_policy_ids()),
    })
}

fn checked_sum(values: [u64; 4]) -> Result<u64, PolicyError> {
    values.into_iter().try_fold(0_u64, |sum, value| {
        sum.checked_add(value).ok_or(PolicyError::Capacity)
    })
}

/// Decode an immutable policy under the caller's validated experiment and
/// resource limits. Nothing is made available until the entire checksum,
/// identities, bounded record counts and canonical ordering are checked.
pub fn load_policy(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
) -> Result<Policy, PolicyError> {
    load_policy_with_profile(path, expected, limits, [4; 3])
}

pub fn load_policy_with_profile(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
    buckets: [u16; 3],
) -> Result<Policy, PolicyError> {
    decode_policy(path, expected, limits, true, buckets, 0)
}

/// Inference can use the independently configured average reservation for
/// averaged-only rows, without enlarging legacy current-policy limits.
pub fn load_policy_with_average_budget(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
    buckets: [u16; 3],
    average_budget: usize,
) -> Result<Policy, PolicyError> {
    decode_policy(path, expected, limits, true, buckets, average_budget)
}

fn averaged_limits(limits: &RunLimits, average_budget: usize) -> Result<RunLimits, PolicyError> {
    // At least the in-memory AverageRow header is charged once per additional
    // averaged-only key. Action spans, paths and vectors reduce that count.
    // The full independent grant also bounds decoded inference allocations.
    let additional_rows = average_budget / size_of::<AverageRow>();
    Ok(RunLimits {
        max_rows: limits
            .max_rows
            .checked_add(additional_rows)
            .ok_or(PolicyError::Capacity)?,
        max_slots: limits
            .max_slots
            .checked_add(
                additional_rows
                    .checked_mul(MAX_MENU_WIDTH)
                    .ok_or(PolicyError::Capacity)?,
            )
            .ok_or(PolicyError::Capacity)?,
        map_bytes: limits
            .map_bytes
            .checked_add(average_budget)
            .ok_or(PolicyError::Capacity)?,
        ..*limits
    })
}

fn decode_policy(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
    retain: bool,
    buckets: [u16; 3],
    average_budget: usize,
) -> Result<Policy, PolicyError> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(PolicyError::Invalid("policy must be a regular file"));
    }
    // The local12 streaming verification path retains at most two rows.
    // Its serialized file ceiling follows admitted row and slot geometry.
    let streaming = !retain && buckets == [12; 3];
    let max_file = max_averaged_policy_file(limits, streaming, average_budget)?;
    if metadata.len() > u64::try_from(max_file).map_err(|_| PolicyError::Capacity)? {
        return Err(PolicyError::Capacity);
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() || opened.len() != metadata.len() {
        return Err(PolicyError::Invalid("policy changed before opening"));
    }
    decode_policy_stream(
        BufReader::with_capacity(limits.scratch_bytes.min(8192), file),
        expected,
        limits,
        retain,
        streaming,
        buckets,
        None,
        average_budget,
    )
}

/// Serialized averaging-only rows occupy less space than their charged
/// in-memory rows. One extra marker per original row is also reserved.
fn max_averaged_policy_file(
    limits: &RunLimits,
    streaming: bool,
    average_budget: usize,
) -> Result<usize, PolicyError> {
    max_policy_file(limits, streaming)?
        .checked_add(average_budget)
        .and_then(|bytes| bytes.checked_add(if streaming { limits.max_rows } else { 0 }))
        .ok_or(PolicyError::Capacity)
}

fn max_policy_file(limits: &RunLimits, streaming: bool) -> Result<usize, PolicyError> {
    let row_bytes = limits
        .max_path
        .checked_mul(2)
        .and_then(|n| n.checked_add(7))
        .ok_or(PolicyError::Capacity)?;
    if streaming {
        limits
            .max_rows
            .checked_mul(row_bytes)
            .and_then(|n| n.checked_add(limits.max_slots.checked_mul(13)?))
    } else {
        Some(limits.map_bytes)
    }
    .and_then(|n| n.checked_add(4096))
    .ok_or(PolicyError::Capacity)
}

#[allow(clippy::too_many_arguments)]
fn decode_policy_stream(
    input: impl Read,
    expected: &RunIdentity,
    limits: &RunLimits,
    retain: bool,
    streaming: bool,
    buckets: [u16; 3],
    mut index: Option<(&mut Vec<usize>, usize)>,
    average_budget: usize,
) -> Result<Policy, PolicyError> {
    adapter::supported_buckets(buckets)?;
    check_identity(expected)?;
    limits.validate()?;
    let rules = adapter::reference_rules()?;
    if expected.rules != *rules.fingerprint().as_bytes() {
        return Err(PolicyError::Incompatible("rules identity"));
    }
    let mut reader = HashReader {
        inner: input,
        hasher: blake3::Hasher::new(),
        position: 0,
    };
    let mut magic = [0; 8];
    reader.read_exact(&mut magic)?;
    let averaged = &magic == AVERAGED_MAGIC;
    let average_limits;
    let limits = if averaged {
        average_limits = averaged_limits(limits, average_budget)?;
        &average_limits
    } else {
        limits
    };
    if averaged {
        let mut contract = [0; AVERAGED_CONTRACT.len()];
        reader.read_exact(&mut contract)?;
        if contract != AVERAGED_CONTRACT {
            return Err(PolicyError::Incompatible("average policy convention"));
        }
    } else {
        if &magic != MAGIC
            && &magic != INTEGER_MAGIC
            && &magic != F32_STORAGE_MAGIC
            && &magic != R2_STORAGE_MAGIC
        {
            return Err(PolicyError::Invalid("policy file kind or version"));
        }
        let mut contract = [0; CONTRACT.len()];
        reader.read_exact(&mut contract)?;
        if contract != CONTRACT {
            return Err(PolicyError::Incompatible("policy convention"));
        }
    }
    let regret_format = if &magic == INTEGER_MAGIC {
        let mut provenance = [0; INTEGER_PROVENANCE.len()];
        reader.read_exact(&mut provenance)?;
        if provenance != INTEGER_PROVENANCE {
            return Err(PolicyError::Incompatible("integer numeric provenance"));
        }
        let format = RegretFormat::I32 {
            units_per_chip: read_u32(&mut reader)?,
        };
        format.validate()?;
        format
    } else if &magic == F32_STORAGE_MAGIC {
        let mut provenance = [0; F32_STORAGE_PROVENANCE.len()];
        reader.read_exact(&mut provenance)?;
        if provenance != F32_STORAGE_PROVENANCE {
            return Err(PolicyError::Incompatible("f32 storage provenance"));
        }
        RegretFormat::F32
    } else if &magic == R2_STORAGE_MAGIC {
        let mut provenance = [0; R2_STORAGE_PROVENANCE.len()];
        reader.read_exact(&mut provenance)?;
        if provenance != R2_STORAGE_PROVENANCE {
            return Err(PolicyError::Incompatible("R2 storage provenance"));
        }
        RegretFormat::DiscountedF64
    } else {
        RegretFormat::F64
    };
    let identity = read_identity(&mut reader)?;
    if identity != *expected {
        return Err(PolicyError::Incompatible(
            "experiment, artifact, rules or menu identity",
        ));
    }
    let source_boundary = read_u64(&mut reader)?;
    if source_boundary > identity.stop_after_passes {
        return Err(PolicyError::Invalid("source boundary"));
    }
    let averaging = if averaged {
        Some(AveragePolicyProvenance::read(&mut reader, source_boundary)?)
    } else {
        None
    };
    let count = usize::try_from(read_u64(&mut reader)?).map_err(|_| PolicyError::Capacity)?;
    let mut counts = [0; 4];
    for n in &mut counts {
        *n = read_u64(&mut reader)?;
    }
    let mut committed_bytes = if streaming {
        2 * size_of::<PolicyRow>()
    } else {
        count
            .checked_mul(size_of::<PolicyRow>())
            .ok_or(PolicyError::Capacity)?
    };
    if count > limits.max_rows
        || committed_bytes > limits.map_bytes
        || checked_sum(counts)? != u64::try_from(count).map_err(|_| PolicyError::Capacity)?
    {
        return Err(PolicyError::Capacity);
    }
    if let Some((offsets, budget)) = index.as_mut() {
        if count
            .checked_mul(size_of::<usize>())
            .ok_or(PolicyError::Capacity)?
            > *budget
        {
            return Err(PolicyError::Capacity);
        }
        offsets
            .try_reserve_exact(count)
            .map_err(|_| PolicyError::Capacity)?;
        if offsets
            .capacity()
            .checked_mul(size_of::<usize>())
            .ok_or(PolicyError::Capacity)?
            > *budget
        {
            return Err(PolicyError::Capacity);
        }
    }
    let mut rows: Vec<PolicyRow> = Vec::new();
    if retain {
        rows.try_reserve_exact(count)
            .map_err(|_| PolicyError::Capacity)?;
        committed_bytes = rows
            .capacity()
            .checked_mul(size_of::<PolicyRow>())
            .ok_or(PolicyError::Capacity)?;
    }
    let mut previous: Option<PolicyRow> = None;
    let mut actual_counts = [0_u64; 4];
    let mut slots = 0_usize;
    for _ in 0..count {
        if let Some((offsets, _)) = index.as_mut() {
            offsets.push(reader.position);
        }
        let key = read_key_with_buckets(&mut reader, limits, buckets)?;
        if previous
            .as_ref()
            .is_some_and(|previous| previous.key >= key)
        {
            return Err(PolicyError::Invalid("duplicate or unsorted policy key"));
        }
        let actions = read_actions(&mut reader)?;
        if let Some(previous) = previous.as_ref().filter(|previous| {
            previous.key.path == key.path
                && previous.key.street == key.street
                && previous.key.actor == key.actor
        }) {
            if previous.actions != actions {
                return Err(PolicyError::Incompatible(
                    "different action ordering at one public decision",
                ));
            }
        } else {
            adapter::validate_key_and_actions_with_buckets(&key, &actions, &rules, buckets)?;
        }
        slots = slots
            .checked_add(actions.len())
            .ok_or(PolicyError::Capacity)?;
        if slots > limits.max_slots {
            return Err(PolicyError::Capacity);
        }
        let mut probabilities = Vec::new();
        probabilities
            .try_reserve_exact(actions.len())
            .map_err(|_| PolicyError::Capacity)?;
        for _ in 0..actions.len() {
            probabilities.push(f32::from_bits(read_u32(&mut reader)?));
        }
        validate_probability_row(&probabilities)?;
        let undefined_average = if let Some(provenance) = &averaging {
            read_undefined(&mut reader, &key, &probabilities, provenance.mode)?
        } else {
            false
        };
        let key_bytes = key
            .path
            .capacity()
            .checked_mul(size_of::<PathEdge>())
            .ok_or(PolicyError::Capacity)?;
        let action_bytes = actions
            .capacity()
            .checked_mul(size_of::<Action>())
            .ok_or(PolicyError::Capacity)?;
        let probability_bytes = probabilities
            .capacity()
            .checked_mul(size_of::<f32>())
            .ok_or(PolicyError::Capacity)?;
        let row_charge = key_bytes
            .checked_add(action_bytes)
            .and_then(|n| n.checked_add(probability_bytes))
            .ok_or(PolicyError::Capacity)?;
        if streaming {
            // Previous and current row buffers may coexist.
            let previous_charge = previous.as_ref().map_or(0, |row| {
                row.key.path.capacity() * size_of::<PathEdge>()
                    + row.actions.capacity() * size_of::<Action>()
                    + row.probabilities.capacity() * size_of::<f32>()
            });
            let simultaneous = committed_bytes
                .checked_add(row_charge)
                .and_then(|n| n.checked_add(previous_charge))
                .and_then(|n| n.checked_add(8192))
                .ok_or(PolicyError::Capacity)?;
            if simultaneous > limits.scratch_bytes {
                return Err(PolicyError::Capacity);
            }
        } else {
            committed_bytes = committed_bytes
                .checked_add(row_charge)
                .ok_or(PolicyError::Capacity)?;
            if committed_bytes > limits.map_bytes {
                return Err(PolicyError::Capacity);
            }
        }
        let street_count = &mut actual_counts[street_index(key.street)];
        *street_count = street_count.checked_add(1).ok_or(PolicyError::Capacity)?;
        let prior = previous.replace(PolicyRow {
            key,
            actions,
            probabilities,
            undefined_average,
        });
        if retain && let Some(prior) = prior {
            rows.push(prior);
        }
    }
    if retain && let Some(prior) = previous {
        rows.push(prior);
    }
    if actual_counts != counts {
        return Err(PolicyError::Invalid("per-street row counts"));
    }
    let digest = reader.hasher.finalize();
    let mut footer = [0; 32];
    reader.inner.read_exact(&mut footer)?;
    if digest.as_bytes() != &footer {
        return Err(PolicyError::Invalid("policy checksum mismatch"));
    }
    if reader.inner.read(&mut [0])? != 0 {
        return Err(PolicyError::Invalid("trailing policy bytes"));
    }
    Ok(Policy {
        identity,
        limits: *limits,
        buckets,
        source_boundary,
        regret_format,
        rows,
        rows_by_street: counts,
        policy_digest: digest.to_hex().to_string(),
        averaging,
    })
}

impl Policy {
    pub fn identity(&self) -> &RunIdentity {
        &self.identity
    }

    pub fn averaging(&self) -> Option<&AveragePolicyProvenance> {
        self.averaging.as_ref()
    }

    pub fn policy_id(&self) -> &'static str {
        self.averaging
            .as_ref()
            .map_or(CURRENT_POLICY_ID, |source| source.mode.id())
    }

    pub fn street_policy_ids(&self) -> [&'static str; 4] {
        self.averaging
            .as_ref()
            .map_or([CURRENT_POLICY_ID; 4], |source| {
                source.mode.street_policy_ids()
            })
    }
    pub fn rows(&self) -> &[PolicyRow] {
        &self.rows
    }
    pub fn rows_by_street(&self) -> [u64; 4] {
        self.rows_by_street
    }
    pub fn source_boundary(&self) -> u64 {
        self.source_boundary
    }

    pub fn regret_format(&self) -> RegretFormat {
        self.regret_format
    }
    pub fn policy_digest(&self) -> &str {
        &self.policy_digest
    }
    pub fn limits(&self) -> &RunLimits {
        &self.limits
    }

    fn classify(&self, key: DecisionKey, actions: &[Action]) -> Result<Lookup, PolicyError> {
        let same_decision = |row: &PolicyRow| {
            row.key.path == key.path && row.key.street == key.street && row.key.actor == key.actor
        };
        let (category, probabilities) = match self.rows.binary_search_by(|row| row.key.cmp(&key)) {
            Ok(index) => {
                let row = &self.rows[index];
                if row.actions != actions {
                    return Err(PolicyError::Incompatible("regenerated action ordering"));
                }
                (row.lookup_category(), row.probabilities.clone())
            }
            Err(index) => {
                // All buckets of a public decision are adjacent when sorted.
                let known = self
                    .rows
                    .get(index)
                    .filter(|row| same_decision(row))
                    .or_else(|| {
                        index
                            .checked_sub(1)
                            .and_then(|i| self.rows.get(i))
                            .filter(|row| same_decision(row))
                    });
                if known.is_some_and(|row| row.actions != actions) {
                    return Err(PolicyError::Incompatible("regenerated action ordering"));
                }
                let category = if known.is_some() {
                    LookupCategory::UnseenBucket
                } else {
                    LookupCategory::UnseenHistory
                };
                (
                    category,
                    vec![1.0_f32 / actions.len() as f32; actions.len()],
                )
            }
        };
        Ok(Lookup {
            category,
            key: Some(key),
            actions: actions.to_vec(),
            probabilities,
            policy_digest: self.policy_digest.clone(),
        })
    }

    pub fn check_environment(
        &self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<(), PolicyError> {
        if self.identity.rules != *rules.fingerprint().as_bytes()
            || self.identity.artifact != model.identity()
            || self.buckets != adapter::model_buckets(model)?
        {
            return Err(PolicyError::Incompatible("rules or card artifact identity"));
        }
        Ok(())
    }

    /// Reconstruct the public path and ordered menu before classifying a miss.
    /// No public API accepts caller-chosen action ordering.
    pub fn lookup(
        &self,
        state: &PublicState,
        context: &HandContext,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
    ) -> Result<Lookup, PolicyError> {
        self.check_environment(rules, model)?;
        let actor = state
            .snapshot()
            .phase
            .actor()
            .ok_or(PolicyError::Invalid("lookup requires a betting decision"))?;
        let path = reconstruct_path(state, context, rules, self.limits.max_path)?;
        let menu = MenuId::SmallV1.generate(state, actor)?;
        if menu.is_forced() {
            observe_actor(state, context.deal(), actor)?;
            return forced_lookup(menu.actions(), &self.policy_digest);
        }
        let key = adapter::decision_key(state, context, actor, &path, model, cache)?;
        self.classify(key, menu.actions())
    }
}

/// Immutable, independently verified current-policy bytes and a compact row
/// offset index. No decoded rows or path/action vectors are retained.
#[derive(Debug)]
pub struct IndexedPolicy {
    header: Policy,
    bytes: Vec<u8>,
    offsets: Vec<usize>,
}

pub fn load_indexed_policy(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
    buckets: [u16; 3],
    analysis_budget: usize,
) -> Result<IndexedPolicy, PolicyError> {
    load_indexed_policy_with_average_budget(path, expected, limits, buckets, analysis_budget, 0)
}

pub fn load_indexed_policy_with_average_budget(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
    buckets: [u16; 3],
    analysis_budget: usize,
    average_budget: usize,
) -> Result<IndexedPolicy, PolicyError> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(PolicyError::Invalid("policy must be a regular file"));
    }
    let len = usize::try_from(metadata.len()).map_err(|_| PolicyError::Capacity)?;
    // Include bounded validation/lookup scratch, metadata and digest capacity.
    let fixed = limits
        .scratch_bytes
        .checked_add(size_of::<IndexedPolicy>())
        .and_then(|n| n.checked_add(64))
        .ok_or(PolicyError::Capacity)?;
    let budget = analysis_budget
        .checked_sub(fixed)
        .ok_or(PolicyError::Capacity)?;
    if len > budget || len > max_averaged_policy_file(limits, true, average_budget)? {
        return Err(PolicyError::Capacity);
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| PolicyError::Capacity)?;
    let index_budget = budget
        .checked_sub(bytes.capacity())
        .ok_or(PolicyError::Capacity)?;
    bytes.resize(len, 0);
    let mut file = File::open(path)?;
    if file.metadata()?.len() != metadata.len() {
        return Err(PolicyError::Invalid("policy changed before opening"));
    }
    file.read_exact(&mut bytes)?;
    if file.read(&mut [0])? != 0 {
        return Err(PolicyError::Invalid("policy changed while reading"));
    }
    let mut offsets = Vec::new();
    let header = decode_policy_stream(
        bytes.as_slice(),
        expected,
        limits,
        false,
        true,
        buckets,
        Some((&mut offsets, index_budget)),
        average_budget,
    )?;
    Ok(IndexedPolicy {
        header,
        bytes,
        offsets,
    })
}

impl IndexedPolicy {
    pub fn averaging(&self) -> Option<&AveragePolicyProvenance> {
        self.header.averaging()
    }

    pub fn policy_id(&self) -> &'static str {
        self.header.policy_id()
    }

    pub fn street_policy_ids(&self) -> [&'static str; 4] {
        self.header.street_policy_ids()
    }

    pub fn policy_digest(&self) -> &str {
        self.header.policy_digest()
    }

    pub fn source_boundary(&self) -> u64 {
        self.header.source_boundary()
    }

    pub fn regret_format(&self) -> RegretFormat {
        self.header.regret_format()
    }

    pub fn limits(&self) -> &RunLimits {
        self.header.limits()
    }

    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.bytes.capacity()
            + self.offsets.capacity() * size_of::<usize>()
            + self.header.policy_digest.capacity()
    }

    pub fn row_count(&self) -> usize {
        self.offsets.len()
    }

    pub fn check_environment(
        &self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<(), PolicyError> {
        self.header.check_environment(rules, model)
    }

    pub fn row(&self, index: usize) -> Result<PolicyRow, PolicyError> {
        let offset = *self
            .offsets
            .get(index)
            .ok_or(PolicyError::Invalid("policy row index"))?;
        let mut reader = &self.bytes[offset..];
        let key = read_key_with_buckets(&mut reader, self.limits(), self.header.buckets)?;
        let actions = read_actions(&mut reader)?;
        let probabilities = (0..actions.len())
            .map(|_| read_u32(&mut reader).map(f32::from_bits))
            .collect::<Result<Vec<_>, _>>()?;
        let undefined_average = if let Some(provenance) = &self.header.averaging {
            read_undefined(&mut reader, &key, &probabilities, provenance.mode)?
        } else {
            false
        };
        Ok(PolicyRow {
            key,
            actions,
            probabilities,
            undefined_average,
        })
    }

    fn classify(&self, key: DecisionKey, actions: &[Action]) -> Result<Lookup, PolicyError> {
        let mut lo = 0;
        let mut hi = self.offsets.len();
        let same_decision = |row: &PolicyRow| {
            row.key.path == key.path && row.key.street == key.street && row.key.actor == key.actor
        };
        let mut exact = None;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let row = self.row(mid)?;
            match row.key.cmp(&key) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    exact = Some(row);
                    break;
                }
            }
        }
        let (category, probabilities) = if let Some(row) = exact {
            if row.actions != actions {
                return Err(PolicyError::Incompatible("regenerated action ordering"));
            }
            (row.lookup_category(), row.probabilities)
        } else {
            let mut category = LookupCategory::UnseenHistory;
            for index in [Some(lo), lo.checked_sub(1)].into_iter().flatten() {
                if index >= self.offsets.len() {
                    continue;
                }
                let row = self.row(index)?;
                if same_decision(&row) {
                    if row.actions != actions {
                        return Err(PolicyError::Incompatible("regenerated action ordering"));
                    }
                    category = LookupCategory::UnseenBucket;
                    break;
                }
            }
            (
                category,
                vec![1.0_f32 / actions.len() as f32; actions.len()],
            )
        };
        Ok(Lookup {
            category,
            key: Some(key),
            actions: actions.to_vec(),
            probabilities,
            policy_digest: self.header.policy_digest.clone(),
        })
    }

    pub fn lookup(
        &self,
        state: &PublicState,
        context: &HandContext,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
    ) -> Result<Lookup, PolicyError> {
        self.check_environment(rules, model)?;
        let actor = state
            .snapshot()
            .phase
            .actor()
            .ok_or(PolicyError::Invalid("lookup requires a betting decision"))?;
        let path = reconstruct_path(state, context, rules, self.limits().max_path)?;
        let menu = MenuId::SmallV1.generate(state, actor)?;
        if menu.is_forced() {
            observe_actor(state, context.deal(), actor)?;
            return forced_lookup(menu.actions(), self.policy_digest());
        }
        let key = adapter::decision_key(state, context, actor, &path, model, cache)?;
        self.classify(key, menu.actions())
    }
}

fn forced_lookup(actions: &[Action], policy_digest: &str) -> Result<Lookup, PolicyError> {
    if actions.len() != 1 {
        return Err(PolicyError::Invalid("forced menu width"));
    }
    Ok(Lookup {
        category: LookupCategory::Forced,
        key: None,
        actions: actions.to_vec(),
        probabilities: vec![1.0],
        policy_digest: policy_digest.to_owned(),
    })
}

/// A legal raise outside the exact menu must not translate to a neighboring
/// ordinal. Invalid actions fail as game errors rather than unseen history.
pub fn observed_ordinal(state: &PublicState, action: Action) -> Result<u8, PolicyError> {
    let actor = state
        .snapshot()
        .phase
        .actor()
        .ok_or(PolicyError::Invalid("observed action outside betting"))?;
    if !legal_actions(state, actor)?.contains(action) {
        return Err(PolicyError::Invalid("observed action is illegal"));
    }
    let menu = MenuId::SmallV1.generate(state, actor)?;
    let ordinal = menu
        .actions()
        .iter()
        .position(|&candidate| candidate == action)
        .ok_or(PolicyError::OffTree(action))?;
    u8::try_from(ordinal).map_err(|_| PolicyError::Capacity)
}

pub fn reconstruct_path(
    state: &PublicState,
    context: &HandContext,
    rules: &ValidatedRules,
    max_path: usize,
) -> Result<Vec<PathEdge>, PolicyError> {
    if state.snapshot().history.len() > max_path {
        return Err(PolicyError::Capacity);
    }
    let mut replayed = PublicState::with_context(rules, context)?;
    let mut path = Vec::new();
    path.try_reserve_exact(state.snapshot().history.len())
        .map_err(|_| PolicyError::Capacity)?;
    for event in &state.snapshot().history {
        match event {
            PublicEvent::Action(action) => {
                let ordinal = observed_ordinal(&replayed, action.action)?;
                replayed = apply(&replayed, action.actor, action.action)?;
                path.push(PathEdge::ActionOrdinal(ordinal));
            }
            PublicEvent::Reveal { street, .. } => {
                replayed = reveal_next(&replayed, context)?;
                path.push(PathEdge::Street(*street));
            }
            PublicEvent::Settlement { .. } => {
                return Err(PolicyError::Invalid("lookup after settlement"));
            }
        }
    }
    if replayed.snapshot() != state.snapshot() {
        return Err(PolicyError::Incompatible("public history does not replay"));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averaged_codec_matches_indexed_lookup_and_keeps_legacy_encoding() {
        let directory = tempfile::tempdir().unwrap();
        let rules = adapter::reference_rules().unwrap();
        let identity = RunIdentity {
            experiment: [1; 32],
            artifact: [2; 32],
            rules: *rules.fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            seed: 17,
            stop_after_passes: 288,
        };
        let limits = RunLimits {
            max_rows: 1,
            ..RunLimits::default()
        };
        let average_budget = 1 << 20;
        let context =
            HandContext::new("average-policy-fixture", rinnegan_cards::deal(17, 0)).unwrap();
        let state = PublicState::with_context(&rules, &context).unwrap();
        let actor = state.snapshot().phase.actor().unwrap();
        let actions = MenuId::SmallV1.generate(&state, actor).unwrap();
        let key = DecisionKey {
            path: Vec::new(),
            street: Street::Preflop,
            actor,
            bucket: 0,
        };
        let provenance = AveragePolicyProvenance {
            mode: AveragePolicyMode::PreflopOnly,
            window_start: 0,
            warmup_end: 0,
            first_boundary: 96,
            interval: 96,
            sample_count: 3,
            completed_samples: 1,
            parent_digest: None,
            preflop_digest: Some([3; 32]),
            postflop_digest: None,
        };
        let average = directory.path().join("average.policy");
        let exact_key = DecisionKey {
            bucket: 1,
            ..key.clone()
        };
        let uniform = vec![1.0 / actions.actions().len() as f64; actions.actions().len()];
        let receipt = export_ordered(
            &average,
            &identity,
            &limits,
            96,
            2,
            [2, 0, 0, 0],
            [4; 3],
            RegretFormat::F64,
            Some((&provenance, average_budget)),
            |writer| {
                write_averaged_row(writer, &key, actions.actions(), &uniform, true)?;
                write_averaged_row(writer, &exact_key, actions.actions(), &uniform, false)
            },
        )
        .unwrap();
        assert_eq!(
            receipt.street_policy_ids,
            Some([
                PREFLOP_POLICY_ID,
                CURRENT_POLICY_ID,
                CURRENT_POLICY_ID,
                CURRENT_POLICY_ID
            ])
        );
        assert!(load_policy(&average, &identity, &limits).is_err());
        assert!(load_indexed_policy(&average, &identity, &limits, [4; 3], 16 << 20).is_err());
        let loaded =
            load_policy_with_average_budget(&average, &identity, &limits, [4; 3], average_budget)
                .unwrap();
        let indexed = load_indexed_policy_with_average_budget(
            &average,
            &identity,
            &limits,
            [4; 3],
            16 << 20,
            average_budget,
        )
        .unwrap();
        assert_eq!(loaded.averaging(), Some(&provenance));
        assert_eq!(indexed.averaging(), Some(&provenance));
        assert_eq!(loaded.policy_id(), PREFLOP_POLICY_ID);
        assert_eq!(loaded.rows()[0], indexed.row(0).unwrap());
        let unseen_key = DecisionKey {
            bucket: 2,
            ..key.clone()
        };
        for (lookup_key, category) in [
            (key.clone(), LookupCategory::UndefinedAverage),
            (exact_key, LookupCategory::Exact),
            (unseen_key, LookupCategory::UnseenBucket),
        ] {
            let lookup = loaded
                .classify(lookup_key.clone(), actions.actions())
                .unwrap();
            assert_eq!(lookup.category, category);
            assert_eq!(
                indexed.classify(lookup_key, actions.actions()).unwrap(),
                lookup
            );
        }
        let legacy = directory.path().join("current.policy");
        let regrets = vec![0.0; actions.actions().len()];
        export_ordered(
            &legacy,
            &identity,
            &limits,
            96,
            1,
            [1, 0, 0, 0],
            [4; 3],
            RegretFormat::F64,
            None,
            |writer| write_policy_row(writer, &key, actions.actions(), RegretView::F64(&regrets)),
        )
        .unwrap();
        let legacy_bytes = std::fs::read(&legacy).unwrap();
        assert_eq!(&legacy_bytes[..8], MAGIC);
        let mut expected = Vec::new();
        write_policy_header(
            &mut expected,
            &identity,
            96,
            1,
            [1, 0, 0, 0],
            RegretFormat::F64,
        )
        .unwrap();
        write_policy_row(
            &mut expected,
            &key,
            actions.actions(),
            RegretView::F64(&regrets),
        )
        .unwrap();
        let digest = blake3::hash(&expected);
        expected.extend_from_slice(digest.as_bytes());
        assert_eq!(legacy_bytes, expected);
        let current =
            load_policy_with_average_budget(&legacy, &identity, &limits, [4; 3], average_budget)
                .unwrap();
        assert_eq!(current.limits(), &limits);
        assert!(current.averaging().is_none());
        assert_eq!(
            current.classify(key, actions.actions()).unwrap().category,
            LookupCategory::Exact
        );
    }

    #[test]
    fn synthetic_forced_descriptor_needs_no_row_or_bucket() {
        // Reachable six-seat betting decisions always have two or more actions.
        // A one-action descriptor explicitly exercises the generic forced path.
        let lookup = forced_lookup(&[Action::Check], "fixture-policy").unwrap();
        assert_eq!(lookup.category, LookupCategory::Forced);
        assert!(lookup.key.is_none());
        assert_eq!(&lookup.actions, &[Action::Check]);
        assert_eq!(&lookup.probabilities, &[1.0]);
        assert!(forced_lookup(&[], "fixture-policy").is_err());
    }
}
