//! Bounded resident experiment and opt-in durable resident lifecycle.
#[path = "resident_native.rs"]
pub(crate) mod native;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Instant,
};

use rinnegan_abstraction::cache::AssignmentCache;
use rinnegan_store::{Ledger, ResidentLimits, StoreError};
use rinnegan_trainer::{
    TrainError,
    digest::logical_digest,
    map,
    micro_io::{CodecError, load_checkpoint_with_receipt},
    policy::export_policy,
    resident::ResidentRun,
};
use serde_json::{Value, json};

use crate::config::{ConfigError, training_config};

const CODEC_TRANSIENT_ALLOWANCE: usize = 1 << 20;
const DISPLAY_BASE_ALLOWANCE: usize = 64 << 10;
// Two shard-indexed arrays (occupancy and warnings), their serialized Value
// entries and pretty-printed JSON must fit simultaneously. Include spare
// vector/string capacity and allow for a duplicate transient report.
const DISPLAY_BYTES_PER_SHARD: usize = 512;
const CHECKPOINT_EXPANSION_FACTOR: usize = 32;

#[derive(Default, Debug)]
pub struct ResidentOptions {
    pub until_pass: Option<u64>,
    pub checkpoint: bool,
    pub stop_file: Option<PathBuf>,
    pub import_checkpoint: Option<PathBuf>,
    pub import_run: Option<PathBuf>,
    pub targeted_fork: Option<PathBuf>,
    pub measure_only: bool,
    pub payload_slots: Option<usize>,
    pub slots_per_shard: Option<usize>,
    pub prefix_nodes: Option<usize>,
    pub prefix_slots: Option<usize>,
    pub numeric_trace_bytes: Option<usize>,
    pub choice_trace_bytes: Option<usize>,
    pub worker_variant: Option<rinnegan_trainer::epoch::WorkerVariant>,
    pub aggregate_cache_bytes: Option<usize>,
    pub averaging: Option<rinnegan_trainer::averaging_window::AverageSchedule>,
}

#[derive(Default, Clone, Copy)]
struct Boundary {
    attempted_pass: Option<u64>,
    committed: u64,
    durable: Option<u64>,
}

impl Boundary {
    fn potential_lost_passes(self) -> u64 {
        self.committed.saturating_sub(self.durable.unwrap_or(0))
    }
}

#[derive(Debug)]
pub struct ResidentFailure {
    code: &'static str,
    exit: u8,
    receipt: Value,
}

impl std::fmt::Display for ResidentFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.receipt.fmt(formatter)
    }
}

impl std::error::Error for ResidentFailure {}

impl ResidentFailure {
    fn new(code: &'static str, exit: u8, message: impl ToString, boundary: Boundary) -> Self {
        Self {
            code,
            exit,
            receipt: json!({
                "status": "rejected",
                "code": code,
                "message": message.to_string(),
                "attempted_pass": boundary.attempted_pass,
                "attempted_epoch": boundary.attempted_pass,
                "last_committed_pass": boundary.committed,
                "last_durable_pass": boundary.durable,
                "potential_lost_passes": boundary.potential_lost_passes(),
                "checkpoint_published": false,
            }),
        }
    }

    fn config(error: ConfigError, boundary: Boundary) -> Self {
        Self::new(error.code(), error.exit_code(), error, boundary)
    }

    fn capacity(
        component: &'static str,
        shard: Option<usize>,
        required: u64,
        available: u64,
        boundary: Boundary,
    ) -> Self {
        let mut failure = Self::new("CAPACITY", 3, "resident capacity exhausted", boundary);
        failure.receipt["component"] = json!(component);
        failure.receipt["shard"] = json!(shard);
        failure.receipt["required"] = json!(required);
        failure.receipt["available"] = json!(available);
        failure
    }

    fn store(error: StoreError, boundary: Boundary) -> Self {
        match error {
            StoreError::Capacity {
                component,
                shard,
                required,
                available,
            } => Self::capacity(component, shard, required, available, boundary),
            StoreError::Allocation => Self::new("CAPACITY", 3, error, boundary),
            StoreError::Numeric(_) => Self::new("NUMERIC", 5, error, boundary),
            StoreError::Integer(ref context) => {
                let mut failure = Self::new("NUMERIC", 5, &error, boundary);
                failure.receipt["integer_regret"] = json!(context);
                failure
            }
            StoreError::F32(ref context) => {
                let mut failure = Self::new("NUMERIC", 5, &error, boundary);
                failure.receipt["f32_regret"] = json!(context);
                failure
            }
            _ => Self::new("INVARIANT", 5, error, boundary),
        }
    }

    fn trainer(error: TrainError, boundary: Boundary) -> Self {
        match error {
            TrainError::Store(error) => Self::store(error, boundary),
            TrainError::ResourceCapacity {
                component,
                required,
                available,
            } => Self::capacity(component, None, required, available, boundary),
            TrainError::Limit(component) => {
                let mut failure = Self::new("CAPACITY", 3, error, boundary);
                failure.receipt["component"] = json!(component);
                failure
            }
            TrainError::Numeric(_) => Self::new("NUMERIC", 5, error, boundary),
            TrainError::Io(_) => Self::new("IO", 4, error, boundary),
            _ => Self::new("INVARIANT", 5, error, boundary),
        }
    }

    fn checkpoint(error: CodecError, boundary: Boundary) -> Self {
        match error {
            CodecError::Allocation => Self::new("CAPACITY", 3, error, boundary),
            CodecError::Io(_) => Self::new("IO", 4, error, boundary),
            CodecError::Train(
                error @ (TrainError::Limit(_)
                | TrainError::ResourceCapacity { .. }
                | TrainError::Store(_)),
            ) => Self::trainer(error, boundary),
            _ => Self::new("CHECKPOINT", 2, error, boundary),
        }
    }

    pub const fn code(&self) -> &'static str {
        self.code
    }

    pub const fn exit_code(&self) -> u8 {
        self.exit
    }

    pub fn receipt(&self) -> &Value {
        &self.receipt
    }
}

fn numeric(boundary: Boundary) -> ResidentFailure {
    ResidentFailure::new("NUMERIC", 5, "resident byte accounting overflow", boundary)
}

fn bytes(value: u64, boundary: Boundary) -> Result<usize, ResidentFailure> {
    usize::try_from(value).map_err(|_| numeric(boundary))
}

fn checked_sum(values: &[usize], boundary: Boundary) -> Result<usize, ResidentFailure> {
    values
        .iter()
        .try_fold(0usize, |total, &n| total.checked_add(n))
        .ok_or_else(|| numeric(boundary))
}

fn display_transient_allowance(
    shards: usize,
    boundary: Boundary,
) -> Result<usize, ResidentFailure> {
    shards
        .checked_mul(DISPLAY_BYTES_PER_SHARD)
        .and_then(|n| n.checked_add(DISPLAY_BASE_ALLOWANCE))
        .ok_or_else(|| numeric(boundary))
}

fn admit_category(
    component: &'static str,
    required: usize,
    available: usize,
    boundary: Boundary,
) -> Result<(), ResidentFailure> {
    if required > available {
        return Err(ResidentFailure::capacity(
            component,
            None,
            u64::try_from(required).map_err(|_| numeric(boundary))?,
            u64::try_from(available).map_err(|_| numeric(boundary))?,
            boundary,
        ));
    }
    Ok(())
}

fn make_limits(
    config: &crate::config::TrainingConfig,
    options: &ResidentOptions,
    boundary: Boundary,
) -> Result<ResidentLimits, ResidentFailure> {
    let source = &config.spec.ledger.reservations;
    let ledger = Ledger {
        payload: bytes(source.payload_bytes, boundary)?,
        index: bytes(source.index_bytes, boundary)?,
        history: bytes(source.history_bytes, boundary)?,
        average: bytes(source.average_bytes, boundary)?,
        cards: bytes(source.cards_bytes, boundary)?,
        workers: bytes(source.workers_bytes, boundary)?,
        merge: bytes(source.merge_bytes, boundary)?,
        other: bytes(source.other_bytes, boundary)?,
    };
    if config.spec.ledger.max_load != 0.8 {
        return Err(ResidentFailure::new(
            "CONFIG",
            2,
            "resident micro reference requires max_load = 0.8",
            boundary,
        ));
    }
    let mut defaults = ResidentLimits::default();
    if config.is_r1() {
        defaults.payload_slots = 32_768;
        defaults.slots_per_shard = 2_048;
        defaults.prefix_nodes = 16_384;
        defaults.prefix_slots = 32_768;
    }
    if let Some(geometry) = config.spec.resident_geometry {
        defaults.payload_slots = geometry.payload_slots;
        defaults.slots_per_shard = geometry.slots_per_shard;
        defaults.prefix_nodes = geometry.prefix_nodes;
        defaults.prefix_slots = geometry.prefix_slots;
        defaults.action_layout = geometry.action_layout;
    }
    let resident = ResidentLimits {
        ledger,
        shard_count: usize::try_from(config.spec.ledger.shards).map_err(|_| numeric(boundary))?,
        payload_slots: options.payload_slots.unwrap_or(defaults.payload_slots),
        slots_per_shard: options.slots_per_shard.unwrap_or(defaults.slots_per_shard),
        prefix_nodes: options.prefix_nodes.unwrap_or(defaults.prefix_nodes),
        prefix_slots: options.prefix_slots.unwrap_or(defaults.prefix_slots),
        max_depth: config.limits.max_path,
        ..defaults
    };
    if config.is_local12() {
        let required = resident
            .required_allocations_for(config.regret_format())
            .map_err(|error| ResidentFailure::store(error, boundary))?;
        ledger
            .check(required)
            .map_err(|error| ResidentFailure::store(error, boundary))?;
    }
    Ok(resident)
}

/// Copy a bounded immutable input into a private file before decode. The bound
/// accounts conservatively for expansion of compact on-disk records to map
/// nodes and keeps the accepted legacy decoder and encoded limits unchanged.
fn bounded_checkpoint_copy(
    source: &Path,
    other_bytes: usize,
    store_other: usize,
    boundary: Boundary,
) -> Result<tempfile::NamedTempFile, ResidentFailure> {
    let available = other_bytes.saturating_sub(store_other);
    admit_category("other", CODEC_TRANSIENT_ALLOWANCE, available, boundary)?;
    // Reserve half of the transient budget for conversion overlap.
    let maximum = (available - CODEC_TRANSIENT_ALLOWANCE) / 2 / CHECKPOINT_EXPANSION_FACTOR;
    let io_error = |error| ResidentFailure::new("IO", 4, error, boundary);
    let metadata = fs::symlink_metadata(source).map_err(io_error)?;
    if !metadata.file_type().is_file() {
        return Err(ResidentFailure::new(
            "CHECKPOINT",
            2,
            "import checkpoint must be a regular file",
            boundary,
        ));
    }
    admit_category(
        "checkpoint_input",
        bytes(metadata.len(), boundary)?,
        maximum,
        boundary,
    )?;
    let input = File::open(source).map_err(io_error)?;
    let mut temporary = tempfile::NamedTempFile::new().map_err(io_error)?;
    let limit = u64::try_from(maximum)
        .map_err(|_| numeric(boundary))?
        .checked_add(1)
        .ok_or_else(|| numeric(boundary))?;
    let copied = io::copy(&mut input.take(limit), temporary.as_file_mut()).map_err(io_error)?;
    admit_category(
        "checkpoint_input",
        bytes(copied, boundary)?,
        maximum,
        boundary,
    )?;
    Ok(temporary)
}

pub fn convert(source: &Path, config: &Path) -> Result<Value, ResidentFailure> {
    native::convert(source, config)
}

pub fn replay(
    config: &Path,
    trace_directory: &Path,
    durable_pass: u64,
    output: &Path,
) -> Result<Value, ResidentFailure> {
    native::replay::run(config, trace_directory, durable_pass, output)
}

pub fn prune_calibrate(run: &Path) -> Result<Value, ResidentFailure> {
    native::prune_calibrate(run)
}

pub fn drift(
    reference: &Path,
    candidate: &Path,
    output: &Path,
    probes: Option<&Path>,
) -> Result<Value, ResidentFailure> {
    native::drift(reference, candidate, output, probes)
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    config: &Path,
    opponent_config: &Path,
    focal: &Path,
    opponent: &Path,
    seed: u64,
    blocks: u64,
    output: &Path,
    probe_output: Option<&Path>,
    visit_output: Option<&Path>,
) -> Result<Value, ResidentFailure> {
    native::evaluate(
        config,
        opponent_config,
        focal,
        opponent,
        seed,
        blocks,
        output,
        probe_output,
        visit_output,
    )
}

pub fn execute(config_path: &Path, options: &ResidentOptions) -> Result<Value, ResidentFailure> {
    if options.checkpoint {
        return native::start(config_path, options);
    }
    if options.stop_file.is_some() {
        return Err(ResidentFailure::new(
            "CONFIG",
            2,
            "stop file requires native checkpoint mode",
            Boundary::default(),
        ));
    }
    if options.averaging.is_some()
        || options.worker_variant.is_some()
        || options.aggregate_cache_bytes.is_some()
    {
        return Err(ResidentFailure::new(
            "CONFIG",
            2,
            "averaging and worker experiments require native checkpoint mode",
            Boundary::default(),
        ));
    }
    let started = Instant::now();
    let mut boundary = Boundary::default();
    let config =
        training_config(config_path).map_err(|error| ResidentFailure::config(error, boundary))?;
    let target = options
        .until_pass
        .unwrap_or(config.identity.stop_after_passes);
    if target > config.identity.stop_after_passes {
        return Err(ResidentFailure::new(
            "CONFIG",
            2,
            "until-pass outside validated schedule",
            boundary,
        ));
    }
    let resident_limits = make_limits(&config, options, boundary)?;
    let ledger = resident_limits.ledger;
    let display_allowance = display_transient_allowance(resident_limits.shard_count, boundary)?;
    // Reserve display and diagnostic capacity before creating the store or
    // building any shard report. The whole inline run size plus small metadata
    // allowance upper-bounds Other's native coordinator/store bookkeeping.
    let metadata_allowance = size_of::<ResidentRun>()
        .checked_add(256)
        .ok_or_else(|| numeric(boundary))?;
    let other_reserved = checked_sum(&[display_allowance, metadata_allowance], boundary)?;
    admit_category("other", other_reserved, ledger.other, boundary)?;
    let restore_started = Instant::now();
    let mut restore_map_bytes = 0;
    let mut import_scratch_bytes = 0;
    let mut restore_nanos = None;
    let mut imported_digest = None;

    let mut run = if let Some(path) = &options.import_checkpoint {
        let temporary = bounded_checkpoint_copy(path, ledger.other, other_reserved, boundary)?;
        let (reference, receipt) =
            load_checkpoint_with_receipt(temporary.path(), &config.identity, &config.limits)
                .map_err(|error| ResidentFailure::checkpoint(error, boundary))?;
        boundary.durable = Some(reference.next_pass);
        if reference.next_pass > target {
            return Err(ResidentFailure::new(
                "CONFIG",
                2,
                "import boundary exceeds requested target",
                boundary,
            ));
        }
        restore_map_bytes = map::usage(&reference.rows, reference.limits)
            .map_err(|error| ResidentFailure::trainer(error, boundary))?
            .bytes;
        admit_category(
            "other",
            checked_sum(
                &[
                    restore_map_bytes
                        .checked_mul(3)
                        .ok_or_else(|| numeric(boundary))?,
                    CODEC_TRANSIENT_ALLOWANCE,
                    64 << 10, // fixed import adapter overhead
                    other_reserved,
                ],
                boundary,
            )?,
            ledger.other,
            boundary,
        )?;
        let restored = ResidentRun::from_reference(&reference, &config.rules, resident_limits)
            .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        import_scratch_bytes = restored.import_scratch_bytes();
        // import_scratch_bytes already includes the temporarily decoded map.
        boundary.committed = restored.next_pass();
        imported_digest = Some(receipt.logical_digest);
        drop(reference);
        drop(temporary);
        restore_nanos = Some(restore_started.elapsed().as_nanos().to_string());
        restored
    } else {
        ResidentRun::new(config.identity, config.limits, resident_limits)
            .map_err(|error| ResidentFailure::trainer(error, boundary))?
    };

    let first_pass = run.next_pass();
    let mut workers_peak = 0;
    let mut cache_allocated = 0;
    let train_started = Instant::now();
    let mut trace_digest = blake3::Hasher::new();
    while run.next_pass() < target {
        boundary.attempted_pass = Some(run.next_pass());
        let mut cache = AssignmentCache::new(config.limits.cache_bytes)
            .map_err(TrainError::from)
            .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        cache_allocated = cache_allocated.max(cache.stats().bytes);
        admit_category(
            "cards",
            checked_sum(
                &[
                    config.model.model_bytes(),
                    cache_allocated,
                    config.model.scratch_bytes(),
                ],
                boundary,
            )?,
            ledger.cards,
            boundary,
        )?;
        let report = match run.run_pass(&config.rules, &config.model, &mut cache, false) {
            Ok(report) => report,
            Err(error) => {
                let mut failure = ResidentFailure::trainer(error, boundary);
                let state = run.metrics();
                failure.receipt["last_state_digest"] = json!(state.physical_digest);
                failure.receipt["last_rows"] = json!(state.rows);
                failure.receipt["last_payload_slots"] = json!(state.payload_slots);
                failure.receipt["last_prefix_count"] = json!(state.prefix_count);
                return Err(failure);
            }
        };
        boundary.committed = run.next_pass();
        workers_peak = workers_peak.max(report.peak_scratch_bytes);
        trace_digest.update(report.trace_digest.as_bytes());
    }
    boundary.attempted_pass = None;
    let train_nanos = train_started.elapsed().as_nanos().to_string();
    let store = run.metrics();
    let mut endpoint_map_bytes = 0;
    let mut endpoint_scratch_charge = 0;
    let mut endpoint_nanos = None;
    let mut logical = None;
    let mut policy_digest = None;
    let mut policy_checksum = None;
    if !options.measure_only {
        let endpoint_started = Instant::now();
        // Bound each expanded reference node by the maximum encoded path,
        // full action metadata, regret vector and conservative BTreeMap costs.
        // Export's validation can briefly hold a second decoded row set.
        let expansion_bound = run
            .expansion_scratch_bytes()
            .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        endpoint_scratch_charge = checked_sum(
            &[
                expansion_bound
                    .checked_mul(2)
                    .ok_or_else(|| numeric(boundary))?,
                CODEC_TRANSIENT_ALLOWANCE,
            ],
            boundary,
        )?;
        admit_category(
            "other",
            checked_sum(
                &[
                    endpoint_scratch_charge,
                    store.allocated.other,
                    display_allowance,
                ],
                boundary,
            )?,
            ledger.other,
            boundary,
        )?;
        let expanded = run
            .expand_reference()
            .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        endpoint_map_bytes = map::usage(&expanded.rows, expanded.limits)
            .map_err(|error| ResidentFailure::trainer(error, boundary))?
            .bytes;
        logical = Some(
            logical_digest(&expanded)
                .map_err(|error| ResidentFailure::checkpoint(error, boundary))?,
        );
        // Existing policy codec computes the canonical identity. The temporary
        // directory is dropped here; no permanent policy or checkpoint appears.
        let directory =
            tempfile::tempdir().map_err(|error| ResidentFailure::new("IO", 4, error, boundary))?;
        let policy = export_policy(&directory.path().join("policy.f32.bin"), &expanded)
            .map_err(|error| ResidentFailure::new("INVARIANT", 5, error, boundary))?;
        policy_digest = Some(policy.policy_digest);
        policy_checksum = Some(policy.file_checksum);
        endpoint_nanos = Some(endpoint_started.elapsed().as_nanos().to_string());
    }
    let cards_peak = checked_sum(
        &[
            config.model.model_bytes(),
            cache_allocated,
            if first_pass < target {
                config.model.scratch_bytes()
            } else {
                0
            },
        ],
        boundary,
    )?;
    let restore_overlap_charge = if options.import_checkpoint.is_some() {
        checked_sum(&[import_scratch_bytes, CODEC_TRANSIENT_ALLOWANCE], boundary)?
    } else {
        0
    };
    let other_peak = checked_sum(
        &[
            store.allocated.other,
            display_allowance,
            restore_overlap_charge.max(endpoint_scratch_charge),
        ],
        boundary,
    )?;
    let peak_charge = Ledger {
        cards: checked_sum(&[store.allocated.cards, cards_peak], boundary)?,
        workers: checked_sum(&[store.allocated.workers, workers_peak], boundary)?,
        merge: store.allocated.merge.max(store.peak_merge),
        other: other_peak,
        ..store.allocated
    };
    ledger
        .check(peak_charge)
        .map_err(|error| ResidentFailure::store(error, boundary))?;
    Ok(json!({
        "status": "ok",
        "backend": "resident-v1",
        "measure_only": options.measure_only,
        "experiment_fingerprint": config.spec.experiment_fingerprint,
        "resolved": {
            "identity": run.identity(),
            "reference_limits": run.limits(),
            "ledger": config.spec.ledger,
            "artifact": blake3::Hash::from(config.model.identity()).to_hex().to_string(),
        },
        "next_pass": run.next_pass(),
        "seat_passes": run.seat_passes(),
        "counters": run.counters(),
        "next_deal": run.next_deal().canonical_bytes(),
        "rows": store.rows,
        "slots": store.payload_slots,
        "native_state_digest": store.physical_digest,
        "trace_digest": trace_digest.finalize().to_hex().to_string(),
        "logical_digest": logical,
        "policy_digest": policy_digest,
        "policy_checksum": policy_checksum,
        "imported_logical_digest": imported_digest,
        "passes_this_invocation": run.next_pass() - first_pass,
        "last_durable_pass": boundary.durable,
        "potential_lost_passes": boundary.potential_lost_passes(),
        "checkpoint_published": false,
        "store": store,
        "peak_category_charge": peak_charge,
        "external_memory": {
            "model_bytes": config.model.model_bytes(),
            "cache_allocated_peak_bytes": cache_allocated,
            "feature_scratch_charge": config.model.scratch_bytes(),
            "cards_peak_charge": cards_peak,
            "workers_peak_charge": workers_peak,
            "restore_reference_map_bytes": restore_map_bytes,
            "import_scratch_bytes": import_scratch_bytes,
            "decoder_transient_allowance": if options.import_checkpoint.is_some() { CODEC_TRANSIENT_ALLOWANCE } else { 0 },
            "comparison_reference_map_bytes": endpoint_map_bytes,
            "comparison_transient_charge": endpoint_scratch_charge,
            "restore_overlap_charge": restore_overlap_charge,
            "display_transient_allowance": display_allowance,
            "display_base_allowance": DISPLAY_BASE_ALLOWANCE,
            "display_bytes_per_shard": DISPLAY_BYTES_PER_SHARD,
        },
        "qualification": config.spec.host,
        "timings": {
            "elapsed_nanos": started.elapsed().as_nanos().to_string(),
            "train_nanos": train_nanos,
            "restore_nanos": restore_nanos,
            "endpoint_comparison_nanos": endpoint_nanos,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_allowance_scales_with_configured_shards() {
        let boundary = Boundary::default();
        assert_eq!(
            display_transient_allowance(4, boundary).unwrap(),
            DISPLAY_BASE_ALLOWANCE + 4 * DISPLAY_BYTES_PER_SHARD
        );
        let allowance = display_transient_allowance(65_536, boundary).unwrap();
        let error = admit_category("other", allowance, 8 << 20, boundary).unwrap_err();
        assert_eq!(error.exit_code(), 3);
        assert!(display_transient_allowance(usize::MAX, boundary).is_err());
    }
}
