//! Bounded chronological left-fold of immutable postflop policy streams.
//! Missing rows contribute uniform mass only when the final policy is requested.
use std::{
    cmp::Ordering,
    fs,
    path::{Path, PathBuf},
};

use rinnegan_game::Action;
use serde::{Deserialize, Serialize};

use crate::{
    DecisionKey, RunIdentity, TrainError,
    snapshots::{
        self, OrderedReader, OrderedWriter, STREAM_SCRATCH, SnapshotMeta, SnapshotReader,
        SnapshotRow,
    },
};

const AGGREGATE_CONTRACT: &str = "snapshot-v1/aggregate-v1/f64-chronological-add/u64-present-count";
const MAX_EXACT_COUNT: u64 = 1 << 53;
const SOURCE_SCRATCH: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AggregateMeta {
    pub identity: RunIdentity,
    pub buckets: [u16; 3],
    pub boundaries: Vec<u64>,
    pub source_checksums: Vec<String>,
    pub rows_by_street: [u64; 4],
    pub checksum: String,
    pub bytes: u64,
}

impl AggregateMeta {
    fn validate_provenance(&self) -> Result<(), TrainError> {
        if self.boundaries.is_empty()
            || self.boundaries.len() != self.source_checksums.len()
            || self.boundaries[0] == 0
            || self.boundaries.windows(2).any(|pair| pair[0] >= pair[1])
            || self
                .source_checksums
                .iter()
                .any(|digest| !snapshots::valid_checksum(digest))
            || self.boundaries.len() as u64 > MAX_EXACT_COUNT
        {
            return Err(TrainError::Invalid("invalid aggregate source sequence"));
        }
        Ok(())
    }

    fn header(&self) -> Result<Vec<u8>, TrainError> {
        self.validate_provenance()?;
        snapshots::header(
            AGGREGATE_CONTRACT,
            &(
                self.identity,
                self.buckets,
                &self.boundaries,
                &self.source_checksums,
            ),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AggregateRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub sums: Vec<f64>,
    pub present: u64,
}

impl AggregateRow {
    fn validate(&self, total: u64) -> Result<(), TrainError> {
        if total > MAX_EXACT_COUNT
            || self.present == 0
            || self.present > total
            || self.actions.len() != self.sums.len()
            || self.actions.len() < 2
        {
            return Err(TrainError::Invalid("invalid aggregate counts"));
        }
        let count = self.present as f64;
        if self
            .sums
            .iter()
            .any(|p| !p.is_finite() || !(0.0..=count).contains(p))
            || (self.sums.iter().sum::<f64>() / count - 1.0).abs() > 1e-12
        {
            return Err(TrainError::Invalid("invalid aggregate sum mass"));
        }
        Ok(())
    }

    pub fn probabilities(&self, total: u64) -> Result<Vec<f64>, TrainError> {
        self.validate(total)?;
        let missing = (total - self.present) as f64 / self.actions.len() as f64;
        let values = self
            .sums
            .iter()
            .map(|sum| (sum + missing) / total as f64)
            .collect::<Vec<_>>();
        snapshots::validate_mass(&values)?;
        Ok(values)
    }

    fn from_snapshot(row: SnapshotRow) -> Self {
        Self {
            key: row.key,
            actions: row.actions,
            sums: row.probabilities,
            present: 1,
        }
    }

    fn add(&mut self, snapshot: SnapshotRow) -> Result<(), TrainError> {
        if self.key != snapshot.key || self.actions != snapshot.actions {
            return Err(TrainError::Invalid("snapshot action order mismatch"));
        }
        self.present = self
            .present
            .checked_add(1)
            .ok_or(TrainError::Numeric("snapshot present count"))?;
        for (sum, p) in self.sums.iter_mut().zip(snapshot.probabilities) {
            // This addition is intentionally chronological, including after restore.
            *sum += p;
        }
        Ok(())
    }
}

pub fn append_scratch_bound(count: usize) -> Result<usize, TrainError> {
    scratch_bound(3, count)
}

fn scratch_bound(streams: usize, count: usize) -> Result<usize, TrainError> {
    count
        .checked_mul(SOURCE_SCRATCH)
        .and_then(|sources| streams.checked_mul(STREAM_SCRATCH)?.checked_add(sources))
        .ok_or(TrainError::Limit("aggregate scratch accounting"))
}

pub struct AggregateReader {
    inner: OrderedReader,
    count: u64,
}

impl AggregateReader {
    pub fn open(
        path: &Path,
        expected: &AggregateMeta,
        scratch_budget: usize,
    ) -> Result<Self, TrainError> {
        snapshots::checked_charge(scratch_bound(1, expected.boundaries.len())?, scratch_budget)?;
        let inner = OrderedReader::open(
            path,
            &expected.header()?,
            expected.buckets,
            expected.rows_by_street,
            &expected.checksum,
            expected.bytes,
        )?;
        Ok(Self {
            inner,
            count: expected.boundaries.len() as u64,
        })
    }

    pub fn next_row(&mut self) -> Result<Option<AggregateRow>, TrainError> {
        let Some(row) = self.inner.next(true)? else {
            return Ok(None);
        };
        let row = AggregateRow {
            key: row.key,
            actions: row.actions,
            sums: row.values,
            present: row.present,
        };
        row.validate(self.count)?;
        Ok(Some(row))
    }
}

pub fn verify_aggregate(
    path: &Path,
    expected: &AggregateMeta,
    scratch_budget: usize,
) -> Result<(), TrainError> {
    let mut reader = AggregateReader::open(path, expected, scratch_budget)?;
    while reader.next_row()?.is_some() {}
    Ok(())
}

pub fn merge_snapshots(
    sources: &[(PathBuf, SnapshotMeta)],
    output: &Path,
    scratch_budget: usize,
    disk_budget: u64,
) -> Result<AggregateMeta, TrainError> {
    snapshots::checked_charge(scratch_bound(3, sources.len())?, scratch_budget)?;
    let (_, first) = sources
        .first()
        .ok_or(TrainError::Invalid("empty snapshot aggregate"))?;
    let mut previous_boundary = 0;
    let mut previous_generation = 0;
    for (_, source) in sources {
        if source.identity != first.identity
            || source.buckets != first.buckets
            || source.boundary <= previous_boundary
            || source.generation <= previous_generation
            || !snapshots::valid_checksum(&source.checksum)
        {
            return Err(TrainError::Invalid("incompatible or unordered snapshots"));
        }
        previous_boundary = source.boundary;
        previous_generation = source.generation;
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stage = tempfile::tempdir_in(parent)?;
    let mut prior: Option<(PathBuf, AggregateMeta)> = None;
    for (index, (path, source)) in sources.iter().enumerate() {
        let destination = if index + 1 == sources.len() {
            output.to_owned()
        } else {
            stage.path().join(format!("fold-{index}.bin"))
        };
        let prior_bytes = prior.as_ref().map_or(0, |(_, meta)| meta.bytes);
        let stage_budget = disk_budget
            .checked_sub(prior_bytes)
            .ok_or(TrainError::Limit("aggregate simultaneous disk allocation"))?;
        let meta = append_snapshot(
            prior.as_ref().map(|(p, m)| (p.as_path(), m)),
            path,
            source,
            &destination,
            scratch_budget,
            stage_budget,
        )?;
        if let Some((old, _)) = prior.replace((destination, meta))
            && index + 1 != sources.len()
        {
            fs::remove_file(old)?;
        }
    }
    let (_, meta) = prior.ok_or(TrainError::Invalid("missing aggregate output"))?;
    Ok(meta)
}

/// Append one boundary to an existing chronological aggregate. The caller budgets
/// any already-retained checkpoint files separately from the newly written output.
pub fn append_snapshot(
    prior: Option<(&Path, &AggregateMeta)>,
    path: &Path,
    source: &SnapshotMeta,
    output: &Path,
    scratch_budget: usize,
    disk_budget: u64,
) -> Result<AggregateMeta, TrainError> {
    let prior_count = prior.map_or(0, |(_, meta)| meta.boundaries.len());
    let count = prior_count
        .checked_add(1)
        .ok_or(TrainError::Limit("aggregate source count"))?;
    snapshots::checked_charge(append_scratch_bound(count)?, scratch_budget)?;
    let (mut boundaries, mut checksums) = if let Some((_, meta)) = prior {
        meta.validate_provenance()?;
        if meta.identity != source.identity
            || meta.buckets != source.buckets
            || meta
                .boundaries
                .last()
                .is_none_or(|last| *last >= source.boundary)
        {
            return Err(TrainError::Invalid("incompatible aggregate continuation"));
        }
        (meta.boundaries.clone(), meta.source_checksums.clone())
    } else {
        (Vec::new(), Vec::new())
    };
    boundaries.push(source.boundary);
    checksums.push(source.checksum.clone());
    let mut meta = AggregateMeta {
        identity: source.identity,
        buckets: source.buckets,
        boundaries,
        source_checksums: checksums,
        rows_by_street: [0; 4],
        checksum: String::new(),
        bytes: 0,
    };
    let mut old = prior
        .map(|(p, m)| AggregateReader::open(p, m, scratch_budget))
        .transpose()?;
    let mut incoming = SnapshotReader::open(path, source, scratch_budget)?;
    let mut writer = OrderedWriter::create(output, &meta.header()?, disk_budget)?;
    let mut left = match &mut old {
        Some(reader) => reader.next_row()?,
        None => None,
    };
    let mut right = incoming.next_row()?;
    loop {
        let row = match (&left, &right) {
            (None, None) => break,
            (Some(a), Some(b)) if a.key.cmp(&b.key) == Ordering::Equal => {
                let mut row = left.take().expect("matched Some");
                row.add(right.take().expect("matched Some"))?;
                left = old.as_mut().expect("left source").next_row()?;
                right = incoming.next_row()?;
                row
            }
            (Some(_), None) => {
                let row = left.take().expect("matched Some");
                left = old.as_mut().expect("left source").next_row()?;
                row
            }
            (Some(a), Some(b)) if a.key < b.key => {
                let row = left.take().expect("matched Some");
                left = old.as_mut().expect("left source").next_row()?;
                row
            }
            _ => {
                let row = AggregateRow::from_snapshot(right.take().expect("matched Some"));
                right = incoming.next_row()?;
                row
            }
        };
        row.validate(count as u64)?;
        writer.row(&row.key, &row.actions, Some(row.present), &row.sums)?;
    }
    (meta.rows_by_street, meta.checksum, meta.bytes) = writer.finish(output)?;
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PathEdge, snapshots::OrderedWriter};
    use rinnegan_game::{Seat, Street};
    use std::io::{Seek, SeekFrom, Write};

    const SCRATCH: usize = 1 << 20;
    const DISK: u64 = 1 << 20;

    fn key(bucket: u16) -> DecisionKey {
        DecisionKey {
            path: vec![PathEdge::Street(Street::Flop)],
            street: Street::Flop,
            actor: Seat::ORDER[0],
            bucket,
        }
    }

    fn snapshot(path: &Path, boundary: u64, rows: &[(u16, [Action; 2], [f64; 2])]) -> SnapshotMeta {
        let mut meta = SnapshotMeta {
            identity: RunIdentity {
                experiment: [1; 32],
                rules: [2; 32],
                menu: [3; 32],
                artifact: [4; 32],
                seed: 17,
                stop_after_passes: 288,
            },
            buckets: [4; 3],
            boundary,
            generation: boundary / 96,
            rows_by_street: [0; 4],
            checksum: String::new(),
            bytes: 0,
        };
        let mut writer = OrderedWriter::create(path, &meta.header().unwrap(), DISK).unwrap();
        for (bucket, actions, values) in rows {
            writer.row(&key(*bucket), actions, None, values).unwrap();
        }
        (meta.rows_by_street, meta.checksum, meta.bytes) = writer.finish(path).unwrap();
        meta
    }

    #[test]
    fn late_row_and_missing_middle_match_chronological_oracle() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["s1", "s2", "s3"].map(|p| dir.path().join(p));
        let actions = [Action::Check, Action::Call];
        let sources = vec![
            (
                paths[0].clone(),
                snapshot(
                    &paths[0],
                    96,
                    &[(0, actions, [1e-16, 1.0 - 1e-16]), (1, actions, [0.1, 0.9])],
                ),
            ),
            (
                paths[1].clone(),
                snapshot(&paths[1], 192, &[(0, actions, [0.25, 0.75])]),
            ),
            (
                paths[2].clone(),
                snapshot(
                    &paths[2],
                    288,
                    &[
                        (0, actions, [0.4, 0.6]),
                        (1, actions, [0.2, 0.8]),
                        (2, actions, [0.8, 0.2]),
                    ],
                ),
            ),
        ];
        let combined = dir.path().join("fold");
        let meta = merge_snapshots(&sources, &combined, SCRATCH, DISK).unwrap();
        let first = dir.path().join("one");
        let second = dir.path().join("two");
        let third = dir.path().join("three");
        let m1 =
            append_snapshot(None, &sources[0].0, &sources[0].1, &first, SCRATCH, DISK).unwrap();
        let m2 = append_snapshot(
            Some((&first, &m1)),
            &sources[1].0,
            &sources[1].1,
            &second,
            SCRATCH,
            DISK,
        )
        .unwrap();
        verify_aggregate(&second, &m2, SCRATCH).unwrap();
        let m3 = append_snapshot(
            Some((&second, &m2)),
            &sources[2].0,
            &sources[2].1,
            &third,
            SCRATCH,
            DISK,
        )
        .unwrap();
        assert_eq!(meta, m3);
        assert_eq!(fs::read(combined).unwrap(), fs::read(&third).unwrap());
        assert_eq!(meta.rows_by_street, [0, 3, 0, 0]);
        let mut reader = AggregateReader::open(&third, &m3, SCRATCH).unwrap();
        let always = reader.next_row().unwrap().unwrap();
        assert_eq!(
            always.sums,
            [(1e-16 + 0.25) + 0.4, ((1.0 - 1e-16) + 0.75) + 0.6]
        );
        let middle = reader.next_row().unwrap().unwrap();
        assert_eq!(middle.present, 2);
        let probe = middle.probabilities(3).unwrap();
        assert!((probe[0] - (0.1 + 0.2 + 0.5) / 3.0).abs() < 1e-15);
        let late = reader.next_row().unwrap().unwrap();
        assert_eq!(late.present, 1);
        let values = late.probabilities(3).unwrap();
        assert!((values[0] - 0.6).abs() < 1e-15 && (values[1] - 0.4).abs() < 1e-15);
        assert!(reader.next_row().unwrap().is_none());
    }

    #[test]
    fn rejects_corruption_order_mismatch_and_resource_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("s1");
        let second = dir.path().join("s2");
        let output = dir.path().join("averaged");
        let actions = [Action::Check, Action::Call];
        let m1 = snapshot(&first, 96, &[(0, actions, [0.4, 0.6])]);
        let m2 = snapshot(
            &second,
            192,
            &[(0, [Action::Call, Action::Check], [0.4, 0.6])],
        );
        let sources = [(first.clone(), m1.clone()), (second, m2)];
        assert!(merge_snapshots(&sources, &output, SCRATCH, DISK).is_err());
        assert!(!output.exists());
        let only = &sources[..1];
        assert!(merge_snapshots(only, &output, 1, DISK).is_err());
        assert!(!output.exists());
        assert!(merge_snapshots(only, &output, SCRATCH, 1).is_err());
        assert!(!output.exists());
        assert!(
            merge_snapshots(
                &[sources[0].clone(), sources[0].clone()],
                &output,
                SCRATCH,
                DISK
            )
            .is_err()
        );
        assert!(!output.exists());
        let mut altered = fs::OpenOptions::new().write(true).open(&first).unwrap();
        altered.seek(SeekFrom::End(-1)).unwrap();
        altered.write_all(&[0xff]).unwrap();
        altered.sync_all().unwrap();
        assert!(snapshots::verify_snapshot(&first, &m1, SCRATCH).is_err());
        assert!(merge_snapshots(only, &output, SCRATCH, DISK).is_err());
        assert!(!output.exists());
    }
}
