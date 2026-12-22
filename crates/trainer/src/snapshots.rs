//! Versioned, ordered postflop-only streams of frozen f64 current policies.
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
};

use rinnegan_game::{Action, Street};
use rinnegan_store::RegretFormat;
use serde::{Deserialize, Serialize};

use crate::{
    DecisionKey, RunIdentity, RunLimits, TrainError, digest, map::street_index,
    micro_io::CodecError, resident::ResidentRun, serial,
};

const SNAPSHOT_CONTRACT: &str = "snapshot-v1/current-v1/f64-le/canonical-v1";
const BUFFER_BYTES: usize = 32 * 1024;
/// One stream buffer, bounded keys/actions, one pending row and codec scratch.
pub const STREAM_SCRATCH: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotMeta {
    pub identity: RunIdentity,
    pub buckets: [u16; 3],
    pub boundary: u64,
    pub generation: u64,
    pub rows_by_street: [u64; 4],
    pub checksum: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub probabilities: Vec<f64>,
}

pub(crate) fn codec(error: CodecError) -> TrainError {
    match error {
        CodecError::Train(error) => error,
        CodecError::Io(error) => TrainError::Io(error),
        CodecError::Invalid(reason) => TrainError::Invalid(reason),
        CodecError::Allocation => TrainError::Limit("snapshot codec allocation"),
    }
}

pub(crate) fn checked_charge(required: usize, available: usize) -> Result<(), TrainError> {
    if required > available {
        return Err(TrainError::ResourceCapacity {
            component: "merge",
            required: required as u64,
            available: available as u64,
        });
    }
    Ok(())
}

pub(crate) fn valid_checksum(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn row_total(counts: [u64; 4]) -> Result<u64, TrainError> {
    if counts[0] != 0 {
        return Err(TrainError::Invalid("preflop in postflop stream"));
    }
    counts.into_iter().try_fold(0u64, |sum, n| {
        sum.checked_add(n)
            .ok_or(TrainError::Numeric("snapshot count"))
    })
}

pub(crate) fn header<T: Serialize>(contract: &str, provenance: &T) -> Result<Vec<u8>, TrainError> {
    let payload = serde_json::to_vec(&(contract, provenance))?;
    let size = u32::try_from(payload.len()).map_err(|_| TrainError::Limit("snapshot header"))?;
    let mut bytes = size.to_le_bytes().to_vec();
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

impl SnapshotMeta {
    pub(crate) fn header(&self) -> Result<Vec<u8>, TrainError> {
        if self.boundary == 0
            || self.generation == 0
            || ![
                crate::epoch::EPOCH_PASSES,
                crate::epoch::BENCHMARK_EPOCH_PASSES,
            ]
            .iter()
            .any(|width| self.generation.checked_mul(*width) == Some(self.boundary))
        {
            return Err(TrainError::Invalid("snapshot boundary or generation"));
        }
        crate::adapter::supported_buckets(self.buckets)?;
        header(
            SNAPSHOT_CONTRACT,
            &(self.identity, self.buckets, self.boundary, self.generation),
        )
    }
}

pub(crate) fn validate_mass(values: &[f64]) -> Result<(), TrainError> {
    if values
        .iter()
        .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        || (values.iter().sum::<f64>() - 1.0).abs() > 1e-12
    {
        return Err(TrainError::Invalid("snapshot probability mass"));
    }
    Ok(())
}

fn validate_action_order(
    previous: Option<&(DecisionKey, Vec<Action>)>,
    key: &DecisionKey,
    actions: &[Action],
) -> Result<(), TrainError> {
    for (index, action) in actions.iter().enumerate() {
        if actions[..index].contains(action) {
            return Err(TrainError::Invalid("duplicate snapshot action"));
        }
    }
    if previous.is_some_and(|(prior, layout)| {
        prior.path == key.path
            && prior.actor == key.actor
            && prior.street == key.street
            && layout != actions
    }) {
        return Err(TrainError::Invalid(
            "inconsistent action layout for one public decision",
        ));
    }
    Ok(())
}

pub(crate) struct StreamWriter {
    file: tempfile::NamedTempFile,
    hasher: blake3::Hasher,
    bytes: u64,
    budget: u64,
}

impl Write for StreamWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let projected = self.bytes.checked_add(data.len() as u64);
        if projected.is_none_or(|n| n > self.budget) {
            return Err(io::Error::other("averaging disk budget exceeded"));
        }
        let written = self.file.write(data)?;
        self.hasher.update(&data[..written]);
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

pub(crate) struct OrderedWriter {
    inner: BufWriter<StreamWriter>,
    previous: Option<(DecisionKey, Vec<Action>)>,
    rows: [u64; 4],
}

impl OrderedWriter {
    pub(crate) fn create(path: &Path, header: &[u8], disk_budget: u64) -> Result<Self, TrainError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file = tempfile::NamedTempFile::new_in(parent)?;
        let mut inner = BufWriter::with_capacity(
            BUFFER_BYTES,
            StreamWriter {
                file,
                hasher: blake3::Hasher::new(),
                bytes: 0,
                budget: disk_budget,
            },
        );
        inner.write_all(header)?;
        Ok(Self {
            inner,
            previous: None,
            rows: [0; 4],
        })
    }

    pub(crate) fn row(
        &mut self,
        key: &DecisionKey,
        actions: &[Action],
        present: Option<u64>,
        values: &[f64],
    ) -> Result<(), TrainError> {
        if key.street == Street::Preflop
            || self.previous.as_ref().is_some_and(|(p, _)| p >= key)
            || values.len() != actions.len()
        {
            return Err(TrainError::Invalid(
                "unordered or incompatible snapshot row",
            ));
        }
        validate_action_order(self.previous.as_ref(), key, actions)?;
        digest::write_key(&mut self.inner, key).map_err(codec)?;
        digest::write_actions(&mut self.inner, actions).map_err(codec)?;
        if let Some(count) = present {
            self.inner.write_all(&count.to_le_bytes())?;
        }
        for value in values {
            self.inner.write_all(&value.to_bits().to_le_bytes())?;
        }
        let count = &mut self.rows[street_index(key.street)];
        *count = count
            .checked_add(1)
            .ok_or(TrainError::Numeric("snapshot row count"))?;
        self.previous = Some((key.clone(), actions.to_vec()));
        Ok(())
    }

    pub(crate) fn finish(self, path: &Path) -> Result<([u64; 4], String, u64), TrainError> {
        let mut inner = self
            .inner
            .into_inner()
            .map_err(|error| error.into_error())?;
        inner.flush()?;
        inner.file.as_file().sync_all()?;
        let checksum = inner.hasher.finalize().to_hex().to_string();
        let bytes = inner.bytes;
        inner
            .file
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
        Ok((self.rows, checksum, bytes))
    }
}

struct StreamReader {
    inner: BufReader<File>,
    hasher: blake3::Hasher,
}

impl Read for StreamReader {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(data)?;
        self.hasher.update(&data[..count]);
        Ok(count)
    }
}

pub(crate) struct OrderedReader {
    inner: StreamReader,
    previous: Option<(DecisionKey, Vec<Action>)>,
    buckets: [u16; 3],
    remaining: u64,
    expected_rows: [u64; 4],
    rows: [u64; 4],
    checksum: String,
    finished: bool,
}

impl OrderedReader {
    pub(crate) fn open(
        path: &Path,
        expected_header: &[u8],
        buckets: [u16; 3],
        expected_rows: [u64; 4],
        checksum: &str,
        bytes: u64,
    ) -> Result<Self, TrainError> {
        let remaining = row_total(expected_rows)?;
        if !valid_checksum(checksum)
            || bytes < expected_header.len() as u64
            || remaining > (bytes - expected_header.len() as u64) / 20
            || !fs::symlink_metadata(path)?.file_type().is_file()
        {
            return Err(TrainError::Invalid("invalid snapshot file identity"));
        }
        let file = File::open(path)?;
        if file.metadata()?.len() != bytes {
            return Err(TrainError::Invalid("snapshot file length"));
        }
        let mut inner = StreamReader {
            inner: BufReader::with_capacity(BUFFER_BYTES, file),
            hasher: blake3::Hasher::new(),
        };
        // Compare an expected, bounded canonical header without trusting lengths from disk.
        let mut actual = [0; 1024];
        for chunk in expected_header.chunks(actual.len()) {
            inner.read_exact(&mut actual[..chunk.len()])?;
            if actual[..chunk.len()] != *chunk {
                return Err(TrainError::Invalid("snapshot provenance mismatch"));
            }
        }
        Ok(Self {
            inner,
            previous: None,
            buckets,
            remaining,
            expected_rows,
            rows: [0; 4],
            checksum: checksum.to_owned(),
            finished: false,
        })
    }

    pub(crate) fn next(&mut self, aggregate: bool) -> Result<Option<RawRow>, TrainError> {
        if self.finished {
            return Ok(None);
        }
        if self.remaining == 0 {
            let mut end = [0; 1];
            if self.inner.read(&mut end)? != 0
                || self.inner.hasher.finalize().to_hex().as_str() != self.checksum
                || self.rows != self.expected_rows
            {
                return Err(TrainError::Invalid(
                    "snapshot stream checksum or row counts",
                ));
            }
            self.finished = true;
            return Ok(None);
        }
        let key =
            digest::read_key_with_buckets(&mut self.inner, &RunLimits::default(), self.buckets)
                .map_err(codec)?;
        let actions = digest::read_actions(&mut self.inner).map_err(codec)?;
        if key.street == Street::Preflop || self.previous.as_ref().is_some_and(|(p, _)| p >= &key) {
            return Err(TrainError::Invalid("unordered or duplicate snapshot key"));
        }
        validate_action_order(self.previous.as_ref(), &key, &actions)?;
        let present = if aggregate {
            digest::read_u64(&mut self.inner).map_err(codec)?
        } else {
            1
        };
        let mut values = Vec::with_capacity(actions.len());
        for _ in &actions {
            values.push(f64::from_bits(
                digest::read_u64(&mut self.inner).map_err(codec)?,
            ));
        }
        self.previous = Some((key.clone(), actions.to_vec()));
        self.rows[street_index(key.street)] += 1;
        self.remaining -= 1;
        Ok(Some(RawRow {
            key,
            actions,
            present,
            values,
        }))
    }
}

pub(crate) struct RawRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub present: u64,
    pub values: Vec<f64>,
}

pub struct SnapshotReader {
    inner: OrderedReader,
}

impl SnapshotReader {
    pub fn open(
        path: &Path,
        expected: &SnapshotMeta,
        scratch_budget: usize,
    ) -> Result<Self, TrainError> {
        checked_charge(STREAM_SCRATCH, scratch_budget)?;
        Ok(Self {
            inner: OrderedReader::open(
                path,
                &expected.header()?,
                expected.buckets,
                expected.rows_by_street,
                &expected.checksum,
                expected.bytes,
            )?,
        })
    }

    pub fn next_row(&mut self) -> Result<Option<SnapshotRow>, TrainError> {
        let Some(row) = self.inner.next(false)? else {
            return Ok(None);
        };
        validate_mass(&row.values)?;
        Ok(Some(SnapshotRow {
            key: row.key,
            actions: row.actions,
            probabilities: row.values,
        }))
    }
}

pub fn verify_snapshot(
    path: &Path,
    expected: &SnapshotMeta,
    scratch_budget: usize,
) -> Result<(), TrainError> {
    let mut reader = SnapshotReader::open(path, expected, scratch_budget)?;
    while reader.next_row()?.is_some() {}
    Ok(())
}

pub fn write_snapshot(
    path: &Path,
    run: &ResidentRun,
    disk_budget: u64,
    scratch_budget: usize,
) -> Result<SnapshotMeta, TrainError> {
    if !run.is_r1() || !run.learning_variant().is_r1() || run.regret_format() != RegretFormat::F64 {
        return Err(TrainError::Invalid("snapshots require f64 R1"));
    }
    let required = run
        .store()
        .canonical_scratch_bound()?
        .checked_add(STREAM_SCRATCH)
        .ok_or(TrainError::Limit("snapshot scratch accounting"))?;
    checked_charge(
        required,
        scratch_budget.min(run.store().limits().ledger.merge),
    )?;
    let mut meta = SnapshotMeta {
        identity: run.identity(),
        buckets: run.buckets(),
        boundary: run.next_pass(),
        generation: run.generation(),
        rows_by_street: [0; 4],
        checksum: String::new(),
        bytes: 0,
    };
    let mut writer = OrderedWriter::create(path, &meta.header()?, disk_budget)?;
    run.visit_typed_rows::<TrainError>(|key, actions, regrets| {
        if key.street != Street::Preflop {
            let probabilities = serial::regret_policy(regrets)?;
            validate_mass(&probabilities)?;
            writer.row(key, actions, None, &probabilities)?;
        }
        Ok(())
    })?;
    let mut expected = run.counters().streets.map(|counter| counter.new_rows);
    expected[0] = 0;
    if writer.rows != expected {
        return Err(TrainError::Invalid(
            "snapshot row counts differ from resident",
        ));
    }
    (meta.rows_by_street, meta.checksum, meta.bytes) = writer.finish(path)?;
    Ok(meta)
}
