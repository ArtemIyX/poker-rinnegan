//! Transactional averaging lifecycle layered on the native f64 checkpoint.
use super::*;
use rinnegan_store::codec::AverageBlob;
use rinnegan_trainer::{
    aggregate::{AggregateMeta, append_scratch_bound, append_snapshot, verify_aggregate},
    average::{PF_RNG_CONTRACT, PreflopAverage},
    averaging_window::{AverageSchedule, AverageWindow},
    policy::{AveragePolicyMode, AveragePolicyProvenance, export_averaged_resident_policy},
    snapshots::{STREAM_SCRATCH, SnapshotMeta, verify_snapshot, write_snapshot},
};
use serde::{Deserialize, Serialize};
use std::io::{BufReader, BufWriter};

const CONTRACT: &str = "policy-averaging-window-v1";
const BUFFER_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotSource {
    blob: AverageBlob,
    meta: SnapshotMeta,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AggregateSource {
    blob: AverageBlob,
    meta: AggregateMeta,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowState {
    contract: String,
    rng_contract: String,
    pub window: AverageWindow,
    parent_digest: Option<String>,
    completed: u64,
    next_due: Option<u64>,
    preflop: Option<AverageBlob>,
    snapshots: Vec<SnapshotSource>,
    aggregate: Option<AggregateSource>,
}

fn invalid_state() -> NativeError {
    NativeError::Invalid("invalid policy averaging window")
}

fn train_error(error: TrainError) -> NativeError {
    checkpoint_state_error(error)
}

fn validate_manifest_reservation(window: AverageWindow) -> Result<(), TrainError> {
    // Native manifests are bounded. Budget the worst-case JSON for source
    // records, reference duplication and existing trainer metadata.
    if window.mode.has_postflop()
        && window
            .sample_count
            .saturating_mul(2048)
            .saturating_add(12 * 1024)
            > rinnegan_store::codec::MANIFEST_MAX_BYTES as u64
    {
        return Err(TrainError::Limit("averaging snapshot manifest reservation"));
    }
    Ok(())
}

fn digest_bytes(digest: &str) -> Result<[u8; 32], NativeError> {
    blake3::Hash::from_hex(digest)
        .map(|hash| *hash.as_bytes())
        .map_err(|_| invalid_state())
}

fn preflop_reader(
    directory: &Path,
    blob: &AverageBlob,
    limits: ResidentLimits,
    max_path: usize,
    completed: u64,
) -> Result<(PreflopAverage, usize), NativeError> {
    let path = blob.path(directory)?;
    let file = File::open(path)?;
    if file.metadata()?.len() != blob.bytes {
        return Err(invalid_state());
    }
    PreflopAverage::read_with_peak(
        BufReader::with_capacity(BUFFER_BYTES, file),
        limits.ledger.average,
        max_path,
        completed,
    )
    .map_err(train_error)
}

impl WindowState {
    pub fn open(
        request: AverageSchedule,
        start: u64,
        config: &TrainingConfig,
        warmup_end: u64,
        parent: Option<&ParentIdentity>,
    ) -> Result<Self, TrainError> {
        if (!config.is_r1()
            || config.learning_variant() != rinnegan_trainer::variant::LearningVariant::R1)
            || config.regret_format() != rinnegan_store::RegretFormat::F64
        {
            return Err(TrainError::Invalid("averaging requires native f64 R1"));
        }
        if request.warmup_end.is_some_and(|end| end < warmup_end) {
            return Err(TrainError::Invalid(
                "averaging cannot include invocation warmup",
            ));
        }
        let request = AverageSchedule {
            warmup_end: Some(request.warmup_end.unwrap_or(warmup_end)),
            ..request
        };
        let window = request.open(
            start,
            config.spec.training.epoch_passes,
            config.identity.stop_after_passes,
        )?;
        validate_manifest_reservation(window)?;
        Ok(Self {
            contract: CONTRACT.into(),
            rng_contract: PF_RNG_CONTRACT.into(),
            window,
            parent_digest: parent.map(|parent| parent.manifest_digest.clone()),
            completed: 0,
            next_due: Some(window.first_boundary),
            preflop: None,
            snapshots: Vec::new(),
            aggregate: None,
        })
    }

    pub fn references(&self) -> Vec<AverageBlob> {
        self.preflop
            .iter()
            .chain(self.snapshots.iter().map(|source| &source.blob))
            .chain(self.aggregate.iter().map(|source| &source.blob))
            .cloned()
            .collect()
    }

    pub fn decode(
        manifest: &Manifest,
        config: &TrainingConfig,
    ) -> Result<Option<Self>, NativeError> {
        let Some(value) = manifest.trainer.get("averaging_window") else {
            if !manifest.average_blobs.is_empty() {
                return Err(invalid_state());
            }
            return Ok(None);
        };
        let state: Self = serde_json::from_value(value.clone()).map_err(|_| invalid_state())?;
        if (!config.is_r1()
            || config.learning_variant() != rinnegan_trainer::variant::LearningVariant::R1)
            || config.regret_format() != rinnegan_store::RegretFormat::F64
            || state.contract != CONTRACT
            || state.rng_contract != PF_RNG_CONTRACT
            || (state.window.start == 0) != state.parent_digest.is_none()
            || state.completed
                != state
                    .window
                    .completed_at(manifest.next_pass)
                    .map_err(train_error)?
            || state.next_due
                != state
                    .window
                    .next_due(state.completed)
                    .map_err(train_error)?
            || state.preflop.is_some() != (state.window.mode.has_preflop() && state.completed != 0)
            || state.aggregate.is_some()
                != (state.window.mode.has_postflop() && state.completed != 0)
            || state.snapshots.len() as u64
                != if state.window.mode.has_postflop() {
                    state.completed
                } else {
                    0
                }
            || state.references() != manifest.average_blobs
        {
            return Err(invalid_state());
        }
        if let Some(parent) = &state.parent_digest {
            digest_bytes(parent)?;
        }
        state
            .window
            .validate(
                config.spec.training.epoch_passes,
                config.identity.stop_after_passes,
            )
            .map_err(train_error)?;
        validate_manifest_reservation(state.window).map_err(train_error)?;
        for (index, snapshot) in state.snapshots.iter().enumerate() {
            if snapshot.meta.identity != config.identity
                || snapshot.meta.buckets != config.buckets()
                || snapshot.meta.boundary
                    != state.window.boundary(index as u64).map_err(train_error)?
                || snapshot.meta.generation
                    != snapshot.meta.boundary / config.spec.training.epoch_passes
                || snapshot.meta.bytes != snapshot.blob.bytes
            {
                return Err(invalid_state());
            }
        }
        if let Some(aggregate) = &state.aggregate
            && (aggregate.meta.identity != config.identity
                || aggregate.meta.buckets != config.buckets()
                || aggregate.meta.bytes != aggregate.blob.bytes
                || aggregate
                    .meta
                    .boundaries
                    .iter()
                    .copied()
                    .ne(state.snapshots.iter().map(|source| source.meta.boundary))
                || aggregate
                    .meta
                    .source_checksums
                    .iter()
                    .ne(state.snapshots.iter().map(|source| &source.meta.checksum)))
        {
            return Err(invalid_state());
        }
        Ok(Some(state))
    }

    pub fn validate_files(
        &self,
        directory: &Path,
        config: &TrainingConfig,
        limits: ResidentLimits,
    ) -> Result<usize, NativeError> {
        let mut peak = 0;
        if let Some(blob) = &self.preflop {
            let (_, restored_peak) = preflop_reader(
                directory,
                blob,
                limits,
                config.limits.max_path,
                self.completed,
            )?;
            peak = restored_peak;
        }
        for snapshot in &self.snapshots {
            verify_snapshot(
                &snapshot.blob.path(directory)?,
                &snapshot.meta,
                limits.ledger.merge,
            )
            .map_err(train_error)?;
        }
        if let Some(aggregate) = &self.aggregate {
            verify_aggregate(
                &aggregate.blob.path(directory)?,
                &aggregate.meta,
                limits.ledger.merge,
            )
            .map_err(train_error)?;
        }
        Ok(peak)
    }

    pub fn advance(
        &mut self,
        run: &ResidentRun,
        writer: &WriterLock,
        directory: &Path,
        config: &TrainingConfig,
        limits: ResidentLimits,
        boundary: Boundary,
    ) -> Result<Option<(Value, usize, usize)>, ResidentFailure> {
        if self.next_due.is_none_or(|due| due > run.next_pass()) {
            return Ok(None);
        }
        if self.next_due != Some(run.next_pass()) {
            return Err(invalid("missed committed averaging boundary", boundary));
        }
        let started = Instant::now();
        let mut next = self.clone();
        let floor = config.spec.storage.min_free_bytes;
        let disk_budget = || -> Result<u64, ResidentFailure> {
            // Reserve room for the simultaneously staged native checkpoint
            // and its growth margin. Existing immutable files already reduce
            // free space, including retained fallback dependencies.
            let available = check_floor(directory, floor, boundary)?;
            let checkpoint = rinnegan_store::codec::forecast_bytes(run.store())
                .map_err(|error| native_failure(error, boundary))?
                .checked_add(1 << 20)
                .ok_or_else(|| numeric(boundary))?;
            let reserve = checkpoint
                .checked_add(checkpoint / 5)
                .ok_or_else(|| numeric(boundary))?;
            Ok(available.saturating_sub(floor).saturating_sub(reserve))
        };
        let mut peak_average = 0;
        let mut peak_merge = 0;
        let mut sweep = Value::Null;
        let mut sweep_nanos = 0;
        let mut snapshot_nanos = 0;
        let mut merge_nanos = 0;
        if self.window.mode.has_preflop() {
            let sweep_started = Instant::now();
            let (previous, restored_peak) = match &self.preflop {
                Some(blob) => preflop_reader(
                    directory,
                    blob,
                    limits,
                    run.limits().max_path,
                    self.completed,
                )
                .map_err(|error| native_failure(error, boundary))?,
                None => (PreflopAverage::default(), 0),
            };
            let (staged, receipt) = previous
                .stage_sweep(run, limits.ledger.average, |_, _| Ok(()))
                .map_err(|error| ResidentFailure::trainer(error, boundary))?;
            peak_average = receipt.peak_bytes.max(restored_peak);
            peak_merge = BUFFER_BYTES;
            drop(previous);
            let path = publish::average_stage_path(writer)
                .map_err(|error| native_failure(error, boundary))?;
            let result = (|| {
                let file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|error| io_failure(error, boundary))?;
                let mut output = BufWriter::with_capacity(
                    BUFFER_BYTES,
                    QuotaWriter {
                        inner: file,
                        remaining: disk_budget()?,
                    },
                );
                staged
                    .write(&mut output)
                    .map_err(|error| ResidentFailure::trainer(error, boundary))?;
                output
                    .flush()
                    .map_err(|error| io_failure(error, boundary))?;
                output
                    .get_ref()
                    .inner
                    .sync_all()
                    .map_err(|error| io_failure(error, boundary))?;
                drop(output);
                publish::seal_average_blob(writer, &path, floor, free_space)
                    .map_err(|error| native_failure(error, boundary))
            })();
            if result.is_err() {
                let _ = fs::remove_file(&path);
            }
            next.preflop = Some(result?);
            sweep = json!(receipt);
            sweep_nanos = sweep_started.elapsed().as_nanos();
        }
        if self.window.mode.has_postflop() {
            let snapshot_started = Instant::now();
            let canonical = run
                .store()
                .canonical_scratch_bound()
                .map_err(|error| ResidentFailure::store(error, boundary))?;
            peak_merge = peak_merge.max(
                canonical
                    .checked_add(STREAM_SCRATCH)
                    .ok_or_else(|| numeric(boundary))?,
            );
            let path = publish::average_stage_path(writer)
                .map_err(|error| native_failure(error, boundary))?;
            let result = (|| {
                let meta = write_snapshot(&path, run, disk_budget()?, limits.ledger.merge)
                    .map_err(|error| ResidentFailure::trainer(error, boundary))?;
                let blob = publish::seal_average_blob(writer, &path, floor, free_space)
                    .map_err(|error| native_failure(error, boundary))?;
                Ok(SnapshotSource { blob, meta })
            })();
            if result.is_err() {
                let _ = fs::remove_file(&path);
            }
            next.snapshots.push(result?);
            snapshot_nanos = snapshot_started.elapsed().as_nanos();
            let merge_started = Instant::now();
            peak_merge = peak_merge.max(
                append_scratch_bound(next.snapshots.len())
                    .map_err(|error| ResidentFailure::trainer(error, boundary))?,
            );
            let source = next
                .snapshots
                .last()
                .ok_or_else(|| invalid("missing new snapshot", boundary))?;
            let source_path = source
                .blob
                .path(directory)
                .map_err(|error| native_failure(error, boundary))?;
            let prior_path = self
                .aggregate
                .as_ref()
                .map(|source| source.blob.path(directory))
                .transpose()
                .map_err(|error| native_failure(error, boundary))?;
            let prior = prior_path
                .as_deref()
                .zip(self.aggregate.as_ref().map(|source| &source.meta));
            let path = publish::average_stage_path(writer)
                .map_err(|error| native_failure(error, boundary))?;
            let result = (|| {
                let meta = append_snapshot(
                    prior,
                    &source_path,
                    &source.meta,
                    &path,
                    limits.ledger.merge,
                    disk_budget()?,
                )
                .map_err(|error| ResidentFailure::trainer(error, boundary))?;
                let blob = publish::seal_average_blob(writer, &path, floor, free_space)
                    .map_err(|error| native_failure(error, boundary))?;
                Ok(AggregateSource { blob, meta })
            })();
            if result.is_err() {
                let _ = fs::remove_file(&path);
            }
            next.aggregate = Some(result?);
            merge_nanos = merge_started.elapsed().as_nanos();
        }
        next.completed = next
            .completed
            .checked_add(1)
            .ok_or_else(|| numeric(boundary))?;
        next.next_due = next
            .window
            .next_due(next.completed)
            .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        let receipt = json!({
            "event": "averaging", "next_pass": run.next_pass(),
            "completed": next.completed, "next_due": next.next_due,
            "sweep": sweep, "sweep_nanos": sweep_nanos.to_string(),
            "snapshot_nanos": snapshot_nanos.to_string(),
            "merge_nanos": merge_nanos.to_string(),
            "elapsed_nanos": started.elapsed().as_nanos().to_string(),
            "average_bytes": peak_average, "merge_peak_bytes": peak_merge, "references": next.references()
        });
        *self = next;
        Ok(Some((receipt, peak_average, peak_merge)))
    }

    pub fn export(
        &self,
        mode: AveragePolicyMode,
        directory: &Path,
        destination: &Path,
        run: &ResidentRun,
        limits: ResidentLimits,
        boundary: Boundary,
    ) -> Result<rinnegan_trainer::policy::PolicyReceipt, ResidentFailure> {
        if self.completed == 0
            || (mode.has_preflop() && !self.window.mode.has_preflop())
            || (mode.has_postflop() && !self.window.mode.has_postflop())
        {
            return Err(invalid("requested average is unavailable", boundary));
        }
        let preflop = if mode.has_preflop() {
            Some(
                preflop_reader(
                    directory,
                    self.preflop
                        .as_ref()
                        .ok_or_else(|| invalid("missing preflop average", boundary))?,
                    limits,
                    run.limits().max_path,
                    self.completed,
                )
                .map_err(|error| native_failure(error, boundary))?
                .0,
            )
        } else {
            None
        };
        let aggregate = if mode.has_postflop() {
            Some(
                self.aggregate
                    .as_ref()
                    .ok_or_else(|| invalid("missing postflop average", boundary))?,
            )
        } else {
            None
        };
        let digest = |blob: &AverageBlob| {
            digest_bytes(&blob.digest).map_err(|error| native_failure(error, boundary))
        };
        let provenance = AveragePolicyProvenance {
            mode,
            window_start: self.window.start,
            warmup_end: self.window.warmup_end,
            first_boundary: self.window.first_boundary,
            interval: self.window.interval,
            sample_count: self.window.sample_count,
            completed_samples: self.completed,
            parent_digest: self
                .parent_digest
                .as_deref()
                .map(digest_bytes)
                .transpose()
                .map_err(|error| native_failure(error, boundary))?,
            preflop_digest: if mode.has_preflop() {
                self.preflop.as_ref().map(digest).transpose()?
            } else {
                None
            },
            postflop_digest: aggregate.map(|source| digest(&source.blob)).transpose()?,
        };
        let aggregate_path = aggregate
            .map(|source| source.blob.path(directory))
            .transpose()
            .map_err(|error| native_failure(error, boundary))?;
        export_averaged_resident_policy(
            destination,
            run,
            &provenance,
            preflop.as_ref(),
            aggregate_path
                .as_deref()
                .zip(aggregate.map(|source| &source.meta)),
            limits.ledger.merge,
            limits.ledger.average,
        )
        .map_err(|error| match error {
            PolicyError::Capacity => ResidentFailure::new("CAPACITY", 3, error, boundary),
            PolicyError::Io(error) => io_failure(error, boundary),
            _ => ResidentFailure::new("POLICY", 2, error, boundary),
        })
    }
}

/// Refuse any staged write beyond the admitted disk quota.
struct QuotaWriter<W> {
    inner: W,
    remaining: u64,
}

impl<W: Write> Write for QuotaWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() as u64 > self.remaining {
            return Err(io::Error::other("averaging disk quota exceeded"));
        }
        let written = self.inner.write(data)?;
        self.remaining -= written as u64;
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
