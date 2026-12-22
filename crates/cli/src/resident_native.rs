//! Durable resident run lifecycle. Checkpoint files and recovery selection belong
//! to the store; model, trainer identity and operator receipts belong here.
use super::*;
#[path = "resident_averaging.rs"]
mod averaging;
#[path = "regret_replay.rs"]
pub(super) mod replay;
use crate::{
    config::{TrainingConfig, read_bounded, resident_training_config},
    manifest::SavePolicy,
    training::{self, CHECKPOINTS, LifecycleError, ResumeProfile, SNAPSHOT},
};
use averaging::WindowState;
use rinnegan_store::{
    codec::{CodecError as NativeError, Manifest, ParentIdentity},
    publish::{self, PublishReceipt, WriterLock},
    restore::{self, Recovery},
};
use rinnegan_trainer::{
    epoch::{EpochExecutor, EpochReport, WorkerVariant},
    policy::{PolicyError, export_resident_policy},
    resident::{
        DigestTimings, ForkIdentity, RESIDENT_CHECKPOINT_OTHER_SCRATCH, TARGETED_STATE_MAX_BYTES,
        namespace_with_buckets,
    },
    variant::LearningVariant,
};
use std::io::Write;

const FORMAT_FILE: &str = "checkpoint-format";
const FORMAT: &[u8] = b"resident-v1\n";
const INTEGER_FORMAT: &[u8] = b"resident-v2\n";
const F32_FORMAT: &[u8] = b"resident-v3\n";
const R2_FORMAT: &[u8] = b"resident-v4\n";
const R3_FORMAT: &[u8] = b"resident-v5\n";

fn format_marker(config: &TrainingConfig) -> &'static [u8] {
    match config.regret_format() {
        rinnegan_store::RegretFormat::F64 if config.spec.training.variant == "R3" => R3_FORMAT,
        rinnegan_store::RegretFormat::F64 => FORMAT,
        rinnegan_store::RegretFormat::I32 { .. } => INTEGER_FORMAT,
        rinnegan_store::RegretFormat::F32 => F32_FORMAT,
        rinnegan_store::RegretFormat::DiscountedF64 => R2_FORMAT,
    }
}

#[derive(serde::Serialize)]
struct EpochTrace<'a, T> {
    first_pass: u64,
    next_pass: u64,
    generation: u64,
    records: &'a T,
}

fn write_epoch_trace<T: serde::Serialize>(
    directory: &Path,
    name: &str,
    trace_bytes: usize,
    disk_floor: u64,
    trace: &EpochTrace<'_, T>,
    boundary: Boundary,
) -> Result<(), ResidentFailure> {
    // Diagnostic records represent in-memory commits. Readers reconcile
    // them against the last durable boundary and detect conflicting retries.
    let required = (trace_bytes as u64)
        .checked_mul(32)
        .and_then(|bytes| bytes.checked_add(4096))
        .and_then(|bytes| bytes.checked_add(disk_floor))
        .ok_or_else(|| numeric(boundary))?;
    check_floor(directory, required, boundary)?;
    let trace_path = directory.join(name);
    fs::create_dir_all(&trace_path).map_err(|error| io_failure(error, boundary))?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| numeric(boundary))?
        .as_nanos();
    let mut trace_file = tempfile::NamedTempFile::new_in(&trace_path)
        .map_err(|error| io_failure(error, boundary))?;
    serde_json::to_writer(&mut trace_file, trace)
        .map_err(|error| ResidentFailure::new("IO", 4, error, boundary))?;
    trace_file
        .as_file()
        .sync_all()
        .map_err(|error| io_failure(error, boundary))?;
    check_floor(directory, disk_floor, boundary)?;
    trace_file
        .persist_noclobber(trace_path.join(format!(
            "pass-{:012}-{timestamp:032}.json",
            trace.first_pass
        )))
        .map_err(|error| io_failure(error.error, boundary))?;
    Ok(())
}

fn io_failure(error: io::Error, boundary: Boundary) -> ResidentFailure {
    ResidentFailure::new("IO", 4, error, boundary)
}

fn lifecycle_failure(error: LifecycleError, boundary: Boundary) -> ResidentFailure {
    ResidentFailure::new(error.code(), error.exit_code(), error, boundary)
}

fn native_failure(error: NativeError, boundary: Boundary) -> ResidentFailure {
    match error {
        NativeError::Incompatible(_) => ResidentFailure::new("CHECKPOINT", 2, error, boundary),
        NativeError::Store(
            error @ (StoreError::Capacity { .. }
            | StoreError::Allocation
            | StoreError::Numeric(_)
            | StoreError::Integer(_)
            | StoreError::F32(_)),
        ) => ResidentFailure::store(error, boundary),
        NativeError::DiskFloor {
            required,
            available,
        } => {
            let mut receipt = ResidentFailure::new("DISK_FLOOR", 3, error, boundary);
            receipt.receipt["required"] = json!(required);
            receipt.receipt["available"] = json!(available);
            receipt
        }
        NativeError::GenerationReceipt {
            ref identity,
            next_pass,
            ..
        } => {
            let boundary = Boundary {
                durable: Some(next_pass),
                ..boundary
            };
            let mut receipt = ResidentFailure::new("CHECKPOINT_IO", 4, &error, boundary);
            receipt.receipt["checkpoint_published"] = json!(true);
            receipt.receipt["checkpoint_identity"] = json!(identity);
            receipt.receipt["generation_receipt_published"] = json!(false);
            receipt
        }
        NativeError::Interrupted {
            boundary: ref stage,
        } => {
            let mut receipt = ResidentFailure::new("CONTROLLED_INTERRUPTION", 6, &error, boundary);
            receipt.receipt["status"] = json!("interrupted");
            receipt.receipt["interruption_boundary"] = json!(stage);
            receipt
        }
        _ => ResidentFailure::new("CHECKPOINT_IO", 4, error, boundary),
    }
}

pub(crate) fn lock_error(error: NativeError) -> ResidentFailure {
    native_failure(error, Boundary::default())
}

fn invalid(message: &'static str, boundary: Boundary) -> ResidentFailure {
    ResidentFailure::new("CONFIG", 2, message, boundary)
}

pub(crate) fn is_native(directory: &Path) -> Result<bool, ResidentFailure> {
    let path = directory.join(FORMAT_FILE);
    let boundary = Boundary::default();
    let directory_metadata =
        fs::symlink_metadata(directory).map_err(|error| io_failure(error, boundary))?;
    if !directory_metadata.is_dir() || directory_metadata.file_type().is_symlink() {
        return Err(invalid("resume/export requires a run directory", boundary));
    }
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
            let format = read_bounded(&path, FORMAT.len())
                .map_err(|error| ResidentFailure::config(error, boundary))?;
            if ![FORMAT, INTEGER_FORMAT, F32_FORMAT, R2_FORMAT, R3_FORMAT]
                .contains(&format.as_slice())
            {
                return Err(invalid("unsupported run checkpoint format", boundary));
            }
            Ok(true)
        }
        Ok(_) => Err(invalid(
            "checkpoint format marker must be a regular file",
            boundary,
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_failure(error, boundary)),
    }
}

const BLUEPRINT_SCRATCH: usize = 8 << 20;
const BLUEPRINT_MAX_FILE: u64 = 2 << 30;
const APPLICATION_WRITE_CAP: u64 = 150 << 30;

// Canonical path tokens occupy two bytes each, each action is nine bytes,
// and each probability four. Charge 1 KiB per row plus both envelopes.
fn blueprint_staging_bytes(
    run: &ResidentRun,
    config: &TrainingConfig,
    boundary: Boundary,
) -> Result<u64, ResidentFailure> {
    if !config.spec.storage.exports_blueprint() {
        return Ok(0);
    }
    let one_file = (run.store().row_count() as u64)
        .checked_mul(1024)
        .and_then(|bytes| bytes.checked_add(1 << 20))
        .ok_or_else(|| numeric(boundary))?;
    if one_file > BLUEPRINT_MAX_FILE {
        return Err(ResidentFailure::capacity(
            "blueprint_file",
            None,
            one_file,
            BLUEPRINT_MAX_FILE,
            boundary,
        ));
    }
    Ok(one_file * 2)
}

fn persistence_admission(
    run: &ResidentRun,
    config: &TrainingConfig,
    directory: &Path,
    limits: ResidentLimits,
    peak: &mut Peak,
    boundary: Boundary,
) -> Result<(), ResidentFailure> {
    let store = run.store().report_light();
    let scratch = other_allowance(limits, boundary)?;
    let compression = if config.spec.storage.zstd_level.is_some() {
        rinnegan_store::codec::COMPRESSION_SCRATCH_BYTES
    } else {
        0
    };
    let blueprint_index = if config.spec.storage.exports_blueprint() {
        let index = store
            .rows
            .checked_mul(40)
            .ok_or_else(|| numeric(boundary))?;
        admit_category("arena_index", index, 256 << 20, boundary)?;
        checked_sum(&[BLUEPRINT_SCRATCH, index], boundary)?
    } else {
        0
    };
    peak.persistence_extra_other = peak
        .persistence_extra_other
        .max(compression.max(blueprint_index));
    admit_category(
        "other",
        checked_sum(
            &[
                store.allocated.other,
                scratch,
                peak.persistence_extra_other,
                run.targeted_extra_memory(),
            ],
            boundary,
        )?,
        limits.ledger.other,
        boundary,
    )?;
    let checkpoint = if config.spec.storage.policy() == SavePolicy::MemoryOnly {
        0
    } else {
        rinnegan_store::codec::forecast_bytes_with_codec(run.store(), config.spec.storage.codec())
            .map_err(|error| native_failure(error, boundary))?
    };
    let target_payload =
        run.targeted_payload_bytes()
            .map_err(|error| ResidentFailure::trainer(error, boundary))? as u64;
    let blueprint_bytes = blueprint_staging_bytes(run, config, boundary)?;
    let staging = checkpoint
        .checked_add(target_payload)
        .and_then(|bytes| bytes.checked_add(blueprint_bytes))
        .ok_or_else(|| numeric(boundary))?;
    let required = config
        .spec
        .storage
        .min_free_bytes
        .checked_add(staging)
        .ok_or_else(|| numeric(boundary))?;
    check_floor(directory, required, boundary)?;
    let writes = peak
        .checkpoint_bytes_written
        .checked_add(staging)
        .ok_or_else(|| numeric(boundary))?;
    let write_cap = if run.targeted_identity().is_some() {
        2u64 << 30
    } else {
        APPLICATION_WRITE_CAP
    };
    if writes > write_cap {
        return Err(ResidentFailure::capacity(
            "application_writes",
            None,
            writes,
            write_cap,
            boundary,
        ));
    }
    Ok(())
}

fn export_blueprint(
    run: &ResidentRun,
    config: &TrainingConfig,
    directory: &Path,
    writer: &WriterLock,
    limits: ResidentLimits,
    logical: &str,
    boundary: Boundary,
) -> Result<Value, ResidentFailure> {
    use rinnegan_arena::{
        Encoding, ReaderLimits,
        export::{self, ExportOptions},
    };
    let staging_bytes = blueprint_staging_bytes(run, config, boundary)?;
    check_floor(
        directory,
        config
            .spec
            .storage
            .min_free_bytes
            .checked_add(staging_bytes)
            .ok_or_else(|| numeric(boundary))?,
        boundary,
    )?;
    let parent = directory.join("blueprints");
    fs::create_dir_all(&parent).map_err(|error| io_failure(error, boundary))?;
    let staging = tempfile::tempdir_in(&parent).map_err(|error| io_failure(error, boundary))?;
    let source = staging.path().join("policy.bin");
    let policy = export_resident_policy(&source, run).map_err(|error| match error {
        PolicyError::Capacity => ResidentFailure::new("CAPACITY", 3, error, boundary),
        PolicyError::Io(error) => io_failure(error, boundary),
        _ => ResidentFailure::new("POLICY", 2, error, boundary),
    })?;
    let source_bytes = fs::metadata(&source)
        .map_err(|error| io_failure(error, boundary))?
        .len();
    let name = format!("pass-{:012}.bp", run.next_pass());
    let path = parent.join(&name);
    let row_count = run.store().row_count();
    let index_bytes = row_count.checked_mul(40).ok_or_else(|| numeric(boundary))?;
    let available = limits
        .ledger
        .other
        .saturating_sub(run.metrics_light().allocated.other)
        .saturating_sub(run.targeted_extra_memory())
        .saturating_sub(other_allowance(limits, boundary)?);
    admit_category(
        "other",
        checked_sum(&[BLUEPRINT_SCRATCH, index_bytes], boundary)?,
        available,
        boundary,
    )?;
    let reader = ReaderLimits {
        max_file_bytes: staging_bytes / 2,
        max_rows: row_count as u64,
        max_slots: run.store().payload_slots() as u64,
        index_bytes,
        scratch_bytes: BLUEPRINT_SCRATCH,
        ..ReaderLimits::default()
    };
    let receipt = export::export(
        &source,
        &path,
        &ExportOptions {
            limits: reader,
            buckets: config.buckets(),
            variant: config.spec.training.variant.clone(),
            variant_fingerprint: config
                .spec
                .learning_fingerprint
                .clone()
                .ok_or_else(|| invalid("missing learning fingerprint", boundary))?,
            generation: format!("resident-{}-{}", run.next_pass(), logical),
            encoding: Encoding::F32,
            expected_source_digest: Some(policy.policy_digest),
            buffer_bytes: 64 << 10,
        },
    )
    .map_err(|error| ResidentFailure::new("BLUEPRINT", 4, error, boundary))?;
    let mut record = json!({
        "path": path, "file": name, "digest": receipt.digest,
        "next_pass": run.next_pass(), "logical_digest": logical,
        "learning_fingerprint": config.spec.learning_fingerprint,
        "file_bytes": receipt.file_bytes, "source_bytes_written": source_bytes,
        "policy_digest": receipt.metadata.source.policy_digest,
        "index_bytes": receipt.index_bytes,
    });
    if let Some(provenance) = run.targeted_provenance() {
        use rinnegan_arena::codec::RowMatch;
        let blueprint = rinnegan_arena::Blueprint::open(&path, reader)
            .map_err(|error| ResidentFailure::new("BLUEPRINT", 4, error, boundary))?;
        let mut exact = 0u64;
        let mut zero_contribution = 0u64;
        let mut one_update = 0u64;
        let mut uniform = 0u64;
        let selection = &run
            .targeted_identity()
            .expect("targeted provenance has identity")
            .paths;
        let mut branch_exact = vec![[[0u64; 4]; 6]; selection.len()];
        let mut pooled_exact = [[0u64; 4]; 6];
        for row in provenance {
            let hit = blueprint
                .find(&row.key)
                .map_err(|error| ResidentFailure::new("BLUEPRINT", 4, error, boundary))?;
            let RowMatch::Exact(hit) = hit else {
                return Err(invalid(
                    "targeted provenance row absent from export",
                    boundary,
                ));
            };
            if hit.actions != row.actions {
                return Err(invalid(
                    "targeted provenance export action layout",
                    boundary,
                ));
            }
            exact += 1;
            let seat = row.key.actor.index();
            let street = rinnegan_trainer::map::street_index(row.key.street);
            let mut selected = false;
            for (path, counts) in selection.iter().zip(&mut branch_exact) {
                if row.key.path.starts_with(path) {
                    selected = true;
                    counts[seat][street] += 1;
                }
            }
            if selected {
                pooled_exact[seat][street] += 1;
            }
            zero_contribution += u64::from(row.nonzero_contributions == 0);
            one_update += u64::from(row.contributions == 1);
            let probabilities = hit
                .probabilities
                .decode()
                .map_err(|error| ResidentFailure::new("BLUEPRINT", 4, error, boundary))?;
            uniform += u64::from(probabilities.windows(2).all(|pair| pair[0] == pair[1]));
        }
        record["targeted_provenance"] = json!({"exact_exported_rows": exact, "zero_nonzero_contribution_rows": zero_contribution, "one_update_rows": one_update, "uniform_rows": uniform, "branch_exact_exported_rows": branch_exact, "pooled_selected_exact_exported_rows": pooled_exact});
    }
    let mut pointer = serde_json::to_vec(&record)
        .map_err(|error| ResidentFailure::new("BLUEPRINT", 4, error, boundary))?;
    pointer.push(b'\n');
    // Seal the independently verified immutable file before replacing the
    // authoritative pointer through the store's platform durability rules.
    publish::publish_run_pointer(writer, "blueprints", "BLUEPRINT_CURRENT", &pointer)
        .map_err(|error| native_failure(error, boundary))?;
    Ok(record)
}

// Save/restore and report temporaries may overlap with the resident store.
// The codec and trainer separately constrain their own allocations; preflight
// the sum here before either can allocate from the Other category.
fn other_allowance(limits: ResidentLimits, boundary: Boundary) -> Result<usize, ResidentFailure> {
    let scratch = checked_sum(
        &[
            rinnegan_store::codec::CODEC_OTHER_SCRATCH_BYTES,
            RESIDENT_CHECKPOINT_OTHER_SCRATCH,
            display_transient_allowance(limits.shard_count, boundary)?,
        ],
        boundary,
    )?;
    admit_category(
        "other",
        checked_sum(&[scratch, size_of::<ResidentRun>() + 256], boundary)?,
        limits.ledger.other,
        boundary,
    )?;
    Ok(scratch)
}

fn next_opponent_words(run: &ResidentRun) -> [u64; 8] {
    let mut opponent = rinnegan_cards::Stream::new(
        run.identity().seed,
        run.next_pass(),
        rinnegan_cards::StreamDomain::Opponent,
    );
    std::array::from_fn(|_| opponent.next_u64())
}

fn state_report(run: &ResidentRun, logical: &str) -> Value {
    let counters = run.counters();
    let slots = run.store().payload_slots();
    let mut report = json!({
        "next_pass": run.next_pass(),
        "seat_passes": run.seat_passes(),
        "logical_digest": logical,
        "counters": counters,
        "rows": run.store().row_count(),
        "slots": slots,
        "next_deal": run.next_deal().canonical_bytes(),
    });
    if let rinnegan_store::RegretFormat::I32 { units_per_chip } = run.store().regret_format() {
        report["regret_format"] = json!({
            "storage": "i32", "units_per_chip": units_per_chip,
            "rounding": "ties-even", "quantizer": "epoch-sum-v1",
        });
    }
    if run.store().regret_format() == rinnegan_store::RegretFormat::F32 {
        report["regret_format"] = json!({
            "storage": "f32", "rounding": "nearest-ties-even",
            "update_contract": rinnegan_store::F32_UPDATE_CONTRACT,
        });
    }
    if run.is_r1() {
        if run.learning_variant() != LearningVariant::R1 {
            report["learning_variant"] = json!(run.learning_variant());
            report["timestamp_allocated_bytes"] = json!(run.store().timestamp_allocated_bytes());
            report["timestamp_live_bytes"] =
                json!(if run.learning_variant() == LearningVariant::R2 {
                    run.store().row_count() as u64 * u64::from(u32::BITS / 8)
                } else {
                    0
                });
        }
        report["committed_epoch"] = json!(run.next_pass() / run.epoch_passes());
        report["trainer_generation"] = json!(run.generation());
        report["learning_fingerprint"] = json!(
            blake3::Hash::from(run.identity().experiment)
                .to_hex()
                .to_string()
        );
    }
    if let Some(identity) = run.targeted_identity() {
        report["targeted_work"] = json!({
            "evaluated_actions": run.targeted_work().expect("validated work counters"),
            "identity": identity,
            "new_rows": run.targeted_provenance().map(|rows| rows.len()),
        });
    }
    report
}

fn build_provenance() -> Value {
    let revision = env!("RINNEGAN_EMBEDDED_REVISION");
    json!({
        "revision": (!revision.is_empty()).then_some(revision),
        "host_target": env!("RINNEGAN_EMBEDDED_TARGET"),
        "toolchain": include_str!("../../../rust-toolchain.toml"),
        "lockfile_blake3": blake3::hash(include_bytes!("../../../Cargo.lock")).to_hex().to_string(),
        "validation": "committed-frozen-state-v1",
    })
}

fn metadata(
    run: &ResidentRun,
    config: &TrainingConfig,
    writer: &WriterLock,
    boundary: Boundary,
) -> Result<Value, ResidentFailure> {
    let mut state = run
        .checkpoint_metadata()
        .map_err(|error| ResidentFailure::trainer(error, boundary))?;
    let targeted_blob = state
        .as_object_mut()
        .and_then(|object| object.remove("targeted"))
        .map(|payload| seal_targeted_payload(writer, payload, boundary))
        .transpose()?;
    let mut metadata = json!({
        "state": state,
        "build": build_provenance(),
        "run_id": config.spec.run_id,
        "storage": {
            "checkpoint_every_epochs": config.spec.storage.checkpoint_every_epochs,
            "keep_generations": config.spec.storage.keep_generations,
            "min_free_bytes": config.spec.storage.min_free_bytes,
        },
        "artifact_components": config.model.manifest().streets.iter().map(|street| json!({
            "component": street.component,
            "digest": street.component_hash,
        })).collect::<Vec<_>>(),
    });
    if let Some(blob) = targeted_blob {
        metadata["targeted_blob"] = blob;
    }
    if config.spec.schema == 2 {
        metadata["storage"]["persistence"] = json!({
            "save_policy": config.spec.storage.policy(),
            "interval_seconds": config.spec.storage.save_interval_seconds,
            "codec": config.spec.storage.checkpoint_codec,
            "zstd_level": config.spec.storage.zstd_level,
            "export_blueprint": config.spec.storage.exports_blueprint(),
            "observation_every_epochs": config.spec.storage.observation_every_epochs,
        });
    }
    if config.is_r1() {
        metadata["experiment_fingerprint"] = json!(config.spec.experiment_fingerprint);
        metadata["learning_fingerprint"] = json!(config.spec.learning_fingerprint);
    }
    Ok(metadata)
}

fn state_metadata<'a>(
    manifest: &'a Manifest,
    config: &TrainingConfig,
) -> Result<&'a Value, NativeError> {
    let metadata = &manifest.trainer;
    let run_id = metadata
        .get("run_id")
        .and_then(Value::as_str)
        .ok_or(NativeError::Invalid("missing resident run identity"))?;
    let storage_field = |field: &str| {
        metadata
            .get("storage")
            .and_then(|value| value.get(field))
            .and_then(Value::as_u64)
            .ok_or(NativeError::Invalid("missing resident storage field"))
    };
    if run_id != config.spec.run_id
        || storage_field("checkpoint_every_epochs")? != config.spec.storage.checkpoint_every_epochs
        || storage_field("keep_generations")? != u64::from(config.spec.storage.keep_generations)
        || storage_field("min_free_bytes")? != config.spec.storage.min_free_bytes
    {
        return Err(NativeError::Incompatible(
            "resident run or storage configuration",
        ));
    }
    if config.is_r1()
        && (metadata["experiment_fingerprint"].as_str()
            != Some(config.spec.experiment_fingerprint.as_str())
            || metadata["learning_fingerprint"].as_str()
                != config.spec.learning_fingerprint.as_deref())
    {
        return Err(NativeError::Incompatible(
            "resident R1 experiment or learning identity",
        ));
    }
    let components = metadata
        .get("artifact_components")
        .and_then(Value::as_array)
        .ok_or(NativeError::Invalid("resident artifact component identity"))?;
    if components.len() != config.model.manifest().streets.len()
        || components
            .iter()
            .zip(&config.model.manifest().streets)
            .any(|(actual, expected)| {
                actual.get("component").and_then(Value::as_str) != Some(expected.component.as_str())
                    || actual.get("digest").and_then(Value::as_str)
                        != Some(expected.component_hash.as_str())
            })
    {
        return Err(NativeError::Incompatible("resident artifact components"));
    }
    metadata
        .get("state")
        .ok_or(NativeError::Invalid("missing resident trainer state"))
}

// The regular manifest remains 32 KiB. Large immutable targeting state is
// separately sealed and authenticated by its exact size and BLAKE3 digest.
const FORK_FILE: &str = "targeted-fork.json";

fn seal_targeted_payload(
    writer: &WriterLock,
    payload: Value,
    boundary: Boundary,
) -> Result<Value, ResidentFailure> {
    let bytes = serde_json::to_vec(&payload)
        .map_err(|error| ResidentFailure::new("INVARIANT", 5, error, boundary))?;
    if bytes.len() > TARGETED_STATE_MAX_BYTES {
        return Err(invalid(
            "targeted checkpoint payload exceeds bound",
            boundary,
        ));
    }
    let digest = publish::seal_targeted_payload(writer, &bytes)
        .map_err(|error| native_failure(error, boundary))?;
    Ok(json!({"digest": digest, "bytes": bytes.len()}))
}

fn fork_binding(directory: &Path) -> Result<Option<ForkIdentity>, ResidentFailure> {
    let boundary = Boundary::default();
    let path = directory.join(FORK_FILE);
    if !path
        .try_exists()
        .map_err(|error| io_failure(error, boundary))?
    {
        return Ok(None);
    }
    let bytes = read_bounded(&path, TARGETED_STATE_MAX_BYTES)
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| ResidentFailure::new("CONFIG", 2, error, boundary))
}

fn hydrate_targeted_state(
    directory: &Path,
    manifest: &Manifest,
    config: &TrainingConfig,
    expected: Option<&ForkIdentity>,
) -> Result<Value, NativeError> {
    let state = state_metadata(manifest, config)?;
    let blob = manifest.trainer.get("targeted_blob");
    match (expected, blob) {
        (None, None) => Ok(state.clone()),
        (Some(_), Some(blob)) => {
            if state.get("targeted").is_some() {
                return Err(NativeError::Invalid("duplicate targeted checkpoint state"));
            }
            let digest = blob["digest"]
                .as_str()
                .filter(|digest| blake3::Hash::from_hex(digest).is_ok())
                .ok_or(NativeError::Invalid("targeted payload digest"))?;
            let size = blob["bytes"]
                .as_u64()
                .filter(|size| *size > 0 && *size <= TARGETED_STATE_MAX_BYTES as u64)
                .ok_or(NativeError::Invalid("targeted payload extent"))?;
            if size.saturating_mul(8) > manifest.limits.ledger.other as u64 {
                return Err(NativeError::Invalid(
                    "targeted recovery scratch exceeds ledger",
                ));
            }
            let bytes = publish::read_targeted_payload(directory, digest, size as usize)?;
            let mut state = state.clone();
            state["targeted"] = serde_json::from_slice(&bytes)?;
            Ok(state)
        }
        _ => Err(NativeError::Incompatible(
            "targeted checkpoint binding missing or unexpected",
        )),
    }
}

fn checkpoint_state_error(error: TrainError) -> NativeError {
    match error {
        TrainError::Invalid(
            "checkpoint trainer identity or limits" | "checkpoint trainer convention",
        ) => NativeError::Incompatible("resident trainer identity, limits or convention"),
        TrainError::Limit(_) => NativeError::Store(StoreError::Capacity {
            component: "trainer_limits",
            shard: None,
            required: 1,
            available: 0,
        }),
        TrainError::ResourceCapacity {
            component,
            required,
            available,
        } => NativeError::Store(StoreError::Capacity {
            component,
            shard: None,
            required,
            available,
        }),
        TrainError::Store(error @ (StoreError::Capacity { .. } | StoreError::Allocation)) => {
            NativeError::Store(error)
        }
        _ => NativeError::Invalid("resident trainer state, legal actions or digest"),
    }
}

fn recover_run(
    directory: &Path,
    config: &TrainingConfig,
    limits: ResidentLimits,
) -> Result<Recovery<(ResidentRun, DigestTimings, usize)>, ResidentFailure> {
    let boundary = Boundary::default();
    let expected_marker = format_marker(config);
    let marker = read_bounded(&directory.join(FORMAT_FILE), expected_marker.len())
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    if marker != expected_marker {
        return Err(invalid(
            "checkpoint marker and configured regret format differ",
            boundary,
        ));
    }
    let expected_fork = fork_binding(directory)?;
    let average_peak = std::cell::Cell::new(0);
    restore::recover_with_format_and_retention(
        &directory.join(CHECKPOINTS),
        namespace_with_buckets(config.identity, config.buckets())
            .map_err(|error| ResidentFailure::trainer(error, Boundary::default()))?,
        limits,
        config.regret_format(),
        config.spec.storage.keep_generations as usize,
        |manifest| {
            let state =
                hydrate_targeted_state(directory, manifest, config, expected_fork.as_ref())?;
            if let Some(expected) = &expected_fork {
                ResidentRun::validate_targeted_checkpoint_metadata(
                    &state,
                    config.identity,
                    config.limits,
                    expected,
                )
            } else {
                ResidentRun::validate_checkpoint_metadata_with_variant(
                    &state,
                    config.identity,
                    config.limits,
                    config.regret_format(),
                    config.learning_variant(),
                )
            }
            .map_err(checkpoint_state_error)?;
            if let Some(window) = WindowState::decode(manifest, config)? {
                average_peak.set(
                    average_peak
                        .get()
                        .max(window.validate_files(directory, config, limits)?),
                );
            }
            Ok(())
        },
        |store, manifest| {
            let state =
                hydrate_targeted_state(directory, manifest, config, expected_fork.as_ref())?;
            let (run, timings) = ResidentRun::from_checkpoint_targeted_timed(
                store,
                &state,
                config.identity,
                config.limits,
                limits,
                &config.rules,
                &manifest.logical_digest,
                config.buckets(),
                expected_fork.as_ref(),
            )
            .map_err(checkpoint_state_error)?;
            if run.is_r1() != config.is_r1()
                || run.epoch_passes() != config.spec.training.epoch_passes
                || run.learning_variant() != config.learning_variant()
            {
                return Err(NativeError::Incompatible(
                    "resident checkpoint training variant",
                ));
            }
            Ok((run, timings, average_peak.get()))
        },
    )
    .map_err(|error| native_failure(error, Boundary::default()))
}

fn check_floor(path: &Path, floor: u64, boundary: Boundary) -> Result<u64, ResidentFailure> {
    let available = free_space(path).map_err(|error| io_failure(error, boundary))?;
    if available < floor {
        return Err(native_failure(
            NativeError::DiskFloor {
                required: floor,
                available,
            },
            boundary,
        ));
    }
    Ok(available)
}

fn event(directory: &Path, value: &Value, boundary: Boundary) -> Result<(), ResidentFailure> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("events.jsonl"))
        .map_err(|error| io_failure(error, boundary))?;
    serde_json::to_writer(&mut file, value)
        .map_err(|error| ResidentFailure::new("IO", 4, error, boundary))?;
    file.write_all(b"\n")
        .and_then(|_| file.sync_all())
        .map_err(|error| io_failure(error, boundary))
}

pub(super) fn start(
    config_path: &Path,
    options: &ResidentOptions,
) -> Result<Value, ResidentFailure> {
    let started = Instant::now();
    let boundary = Boundary::default();
    if options.measure_only
        || options.import_checkpoint.is_some()
        || options.payload_slots.is_some()
        || options.slots_per_shard.is_some()
        || options.prefix_nodes.is_some()
        || options.prefix_slots.is_some()
    {
        return Err(invalid(
            "checkpoint mode requires the saved configuration's resident capacities",
            boundary,
        ));
    }
    let config = resident_training_config(config_path)
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    if config.spec.schema == 1 && config.spec.storage.keep_generations < 2 {
        return Err(invalid(
            "legacy resident publication requires at least two generations",
            boundary,
        ));
    }
    if options.import_run.is_some() && config.spec.schema != 2 {
        return Err(invalid("resident import requires schema 2", boundary));
    }
    if options.targeted_fork.is_some()
        && (options.import_run.is_none()
            || config.spec.schema != 2
            || !config.is_r1()
            || config.spec.storage.policy() != SavePolicy::Periodic
            || config.spec.storage.keep_generations < 2)
    {
        return Err(invalid(
            "targeted fork requires imported R1 with periodic retained checkpoints",
            boundary,
        ));
    }
    if config.spec.schema == 2
        && (options.averaging.is_some()
            || options.worker_variant.is_some()
            || options.aggregate_cache_bytes.is_some())
    {
        return Err(invalid(
            "schema 2 excludes averaging and worker experiments",
            boundary,
        ));
    }
    if config.spec.training.diagnostic_source.is_some() {
        return Err(invalid(
            "diagnostic source configurations require regret-convert",
            boundary,
        ));
    }
    if config.is_local12()
        && config.spec.training.epoch_passes == 384
        && options.until_pass.is_none()
    {
        return Err(invalid(
            "local12 benchmark requires an explicit until-pass",
            boundary,
        ));
    }
    let target = options.until_pass.unwrap_or_else(|| {
        if config.is_local12() {
            config.identity.stop_after_passes.min(100_032)
        } else {
            config.identity.stop_after_passes
        }
    });

    if target == 0
        || target > config.identity.stop_after_passes
        || !target.is_multiple_of(config.spec.training.epoch_passes)
    {
        return Err(invalid(
            if config.is_r1() {
                "until-pass must be aligned with the validated schedule"
            } else {
                "until-pass must be within the validated schedule"
            },
            boundary,
        ));
    }
    let startup_nanos = started.elapsed().as_nanos();
    let admission_started = Instant::now();
    let limits = make_limits(&config, options, boundary)?;
    other_allowance(limits, boundary)?;
    let workers = config.spec.training.workers;
    let mut peak = Peak::new(&config, boundary)?;
    if let Some(request) = options.averaging {
        peak.averaging = Some(
            WindowState::open(request, 0, &config, 0, None)
                .map_err(|error| ResidentFailure::trainer(error, boundary))?,
        );
        peak.new_averaging_window = true;
    }
    if (options.numeric_trace_bytes.is_some() || options.choice_trace_bytes.is_some())
        && !config.is_r1()
    {
        return Err(invalid("numeric tracing requires R1", boundary));
    }
    peak.stop_file = options.stop_file.clone();
    peak.resume_profile.numeric_trace_bytes = options.numeric_trace_bytes;
    peak.resume_profile.choice_trace_bytes = options.choice_trace_bytes;
    peak.resume_profile.worker_variant = options.worker_variant;
    peak.resume_profile.aggregate_cache_bytes = options.aggregate_cache_bytes;
    if (options.worker_variant.is_some() || options.aggregate_cache_bytes.is_some())
        && !config.is_r1()
    {
        return Err(invalid(
            "worker experiment requires an epoch variant",
            boundary,
        ));
    }
    admit_workers(&config, limits, workers, boundary, &mut peak)?;
    peak.profile.startup_nanos = startup_nanos;
    peak.profile.admission_nanos = admission_started.elapsed().as_nanos();
    // Snapshot input components are bounded and copied before the resident
    // store is allocated. Drop the original model before reopening the copy.
    let snapshot_cards = checked_sum(&[config.model.model_bytes(), 2 << 20], boundary)?;
    admit_category("cards", snapshot_cards, limits.ledger.cards, boundary)?;
    let parent = config
        .run_root
        .ancestors()
        .find(|ancestor| ancestor.is_dir())
        .ok_or_else(|| invalid("run root has no existing parent directory", boundary))?;
    check_floor(parent, config.spec.storage.min_free_bytes, boundary)?;
    if config.spec.schema == 2 {
        let planned = json!({
            "save_policy": config.spec.storage.policy(),
            "export_blueprint": config.spec.storage.exports_blueprint(),
            "retention": config.spec.storage.keep_generations,
            "loss_warning": "Unexpected termination can lose all work after the last verified checkpoint. Blueprint files cannot resume training."
        });
        eprintln!("{planned}");
        let reserve = if config.spec.storage.zstd_level.is_some() {
            rinnegan_store::codec::COMPRESSION_SCRATCH_BYTES
        } else if config.spec.storage.exports_blueprint() {
            12 << 20
        } else {
            0
        };
        if reserve > 0 {
            admit_category(
                "persistence_scratch",
                reserve,
                limits
                    .ledger
                    .other
                    .saturating_sub(other_allowance(limits, boundary)?),
                boundary,
            )?;
        }
    }
    let directory = config.run_root.join(&config.spec.run_id);
    fs::create_dir_all(&config.run_root)
        .and_then(|_| fs::create_dir(&directory))
        .map_err(|error| io_failure(error, boundary))?;
    let writer = WriterLock::acquire(&directory).map_err(lock_error)?;
    training::snapshot_inputs(&directory, &config)
        .map_err(|error| lifecycle_failure(error, boundary))?;
    let format_marker = format_marker(&config);
    training::write_new_exact(&directory.join(FORMAT_FILE), format_marker)
        .map_err(|error| lifecycle_failure(error, boundary))?;
    // The portable snapshot lives under config/; the root copy is for direct
    // inspection with paths relative to the run directory.
    let resolved = config
        .snapshot_toml
        .replace("../cards/manifest.json", "cards/manifest.json")
        .replace("run_root = \"../..\"", "run_root = \"..\"");
    training::write_new_exact(&directory.join("resolved.toml"), resolved.as_bytes())
        .map_err(|error| lifecycle_failure(error, boundary))?;
    training::write_json(
        &directory.join("environment.json"),
        &json!({
            "build": build_provenance(), "host": config.spec.host, "ledger": config.spec.ledger,
        }),
    )
    .map_err(|error| lifecycle_failure(error, boundary))?;
    let identity = config.identity;
    let reference_limits = config.limits;
    let experiment = config.spec.experiment_fingerprint.clone();
    drop(config);
    let config = resident_training_config(&directory.join(SNAPSHOT))
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    if config.identity != identity
        || config.limits != reference_limits
        || config.spec.experiment_fingerprint != experiment
    {
        return Err(invalid("snapshotted experiment identity differs", boundary));
    }
    peak.sample_host("before-allocation", boundary)?;
    let run =
        if let Some(source) = &options.import_run {
            let _source_reader = WriterLock::acquire_reader(source).map_err(lock_error)?;
            let source_config = resident_training_config(&source.join(SNAPSHOT))
                .map_err(|error| ResidentFailure::config(error, boundary))?;
            if source_config.identity != config.identity
                || source_config.limits != config.limits
                || source_config.spec.resident_geometry != config.spec.resident_geometry
                || source_config.spec.learning_fingerprint != config.spec.learning_fingerprint
            {
                return Err(invalid(
                    "imported run learning identity, schedule or geometry differs",
                    boundary,
                ));
            }
            let overlapping_cards = checked_sum(
                &[
                    config.model.model_bytes(),
                    source_config.model.model_bytes(),
                ],
                boundary,
            )?;
            admit_category("cards", overlapping_cards, limits.ledger.cards, boundary)?;
            peak.cards = peak.cards.max(overlapping_cards);
            let restored = recover_run(source, &source_config, limits)?;
            let (mut run, timings, _) = restored.value;
            if WindowState::decode(&restored.manifest, &source_config)
                .map_err(|error| native_failure(error, boundary))?
                .is_some()
                || run.targeted_identity().is_some()
                || (if options.targeted_fork.is_some() {
                    run.next_pass() != target
                } else {
                    run.next_pass() >= target
                })
            {
                return Err(invalid(
                    "import requires unaveraged state before target",
                    boundary,
                ));
            }
            if let Some(path) = &options.targeted_fork {
                let bytes = read_bounded(path, TARGETED_STATE_MAX_BYTES)
                    .map_err(|error| ResidentFailure::config(error, boundary))?;
                let fork: ForkIdentity = serde_json::from_slice(&bytes)
                    .map_err(|error| ResidentFailure::new("CONFIG", 2, error, boundary))?;
                if restored.receipt.fallback
                    || fork.parent_manifest_digest != restored.receipt.identity.manifest_digest
                    || fork.parent_logical_digest != restored.manifest.logical_digest
                    || fork.predecessor_manifest_digest.as_deref()
                        != restored
                            .manifest
                            .parent
                            .as_ref()
                            .map(|parent| parent.manifest_digest.as_str())
                {
                    return Err(invalid(
                        "targeted fork parent manifest or predecessor mismatch",
                        boundary,
                    ));
                }
                run.activate_targeted_fork(fork, &config.rules)
                    .map_err(|error| ResidentFailure::trainer(error, boundary))?;
                training::write_new_exact(&directory.join(FORK_FILE), &bytes)
                    .map_err(|error| lifecycle_failure(error, boundary))?;
            }
            peak.profile.restore_digest = timings;
            let mut copied_samples = Vec::new();
            for sample in read_capacity_samples(source, run.next_pass(), boundary)? {
                record_capacity_sample(&directory, &sample, &mut copied_samples, boundary)?;
            }
            training::write_json(&directory.join("import.json"), &json!({
            "source": source, "receipt": restored.receipt,
            "next_pass": run.next_pass(), "logical_digest": restored.manifest.logical_digest,
            "learning_fingerprint": config.spec.learning_fingerprint,
        })).map_err(|error| lifecycle_failure(error, boundary))?;
            Ok(run)
        } else if config.is_r1() {
            ResidentRun::new_r1_with_profile_format_and_variant(
                config.identity,
                config.limits,
                limits,
                config.spec.training.epoch_passes,
                config.buckets(),
                config.regret_format(),
                config.learning_variant(),
            )
        } else {
            ResidentRun::new(config.identity, config.limits, limits)
        }
        .map_err(|error| ResidentFailure::trainer(error, boundary))?;
    peak.sample_host("after-allocation", boundary)?;
    event(
        &directory,
        &json!({"event": "start", "run_id": config.spec.run_id, "next_pass": run.next_pass()}),
        boundary,
    )?;
    execute(
        run,
        &config,
        &directory,
        &writer,
        target,
        started,
        None,
        None,
        limits,
        workers,
        Peak {
            cards: snapshot_cards.max(peak.cards),
            ..peak
        },
    )
}

pub(crate) fn resume(
    directory: &Path,
    additional_epochs: u64,
    override_workers: Option<u32>,
    override_cadence: Option<u64>,
    profile: ResumeProfile,
    stop_file: Option<&Path>,
) -> Result<Value, ResidentFailure> {
    let started = Instant::now();
    let lock = if additional_epochs == 0 {
        WriterLock::acquire_reader(directory)
    } else {
        WriterLock::acquire(directory)
    }
    .map_err(lock_error)?;
    let boundary = Boundary::default();
    let config = resident_training_config(&directory.join(SNAPSHOT))
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    let startup_nanos = started.elapsed().as_nanos();
    let admission_started = Instant::now();
    let limits = make_limits(&config, &ResidentOptions::default(), boundary)?;
    if config.spec.schema == 2
        && (override_workers.is_some() || override_cadence.is_some() || profile.requested())
    {
        return Err(invalid(
            "schema 2 requires fixed execution and persistence settings",
            boundary,
        ));
    }
    if profile.averaging.is_some() && config.learning_variant() != LearningVariant::R1 {
        return Err(invalid("averaging is unsupported with R2 or R3", boundary));
    }
    if profile.requested() && (!config.is_r1() || additional_epochs == 0) {
        return Err(invalid(
            "profiling overrides require mutable R1 continuation",
            boundary,
        ));
    }
    if (profile.warmup_epochs != 0 && profile.warmup_epochs >= additional_epochs)
        || (profile.warmup_digest && profile.warmup_epochs == 0)
    {
        return Err(invalid(
            "warmup requires a nonempty timed interval",
            boundary,
        ));
    }
    other_allowance(limits, boundary)?;
    if override_workers.is_some() && (!config.is_r1() || additional_epochs == 0) {
        return Err(invalid(
            "worker override requires mutable R1 continuation",
            boundary,
        ));
    }
    if override_cadence
        .is_some_and(|cadence| cadence == 0 || !config.is_r1() || additional_epochs == 0)
    {
        return Err(invalid(
            "checkpoint cadence override requires positive cadence and mutable R1 continuation",
            boundary,
        ));
    }
    let workers = override_workers.unwrap_or(config.spec.training.workers);
    let mut peak = Peak::new(&config, boundary)?;
    peak.stop_file = stop_file.map(Path::to_path_buf);
    peak.resume_profile = profile;
    peak.configured_workers = workers;
    peak.profile.startup_nanos = startup_nanos;
    if let Some(cadence) = override_cadence {
        peak.checkpoint_every_epochs = cadence;
    }
    if additional_epochs != 0 {
        admit_workers(&config, limits, workers, boundary, &mut peak)?;
    }
    peak.sample_host("before-restore", boundary)?;
    peak.profile.admission_nanos = admission_started.elapsed().as_nanos();
    let restore_started = Instant::now();
    let recovered = recover_run(directory, &config, limits)?;
    peak.profile.restore_nanos = restore_started.elapsed().as_nanos();
    let (run, digest_timings, average_peak) = recovered.value;
    if let Some(work) = profile.target_action_work
        && (additional_epochs == 0
            || run
                .targeted_work()
                .map_err(|error| ResidentFailure::trainer(error, boundary))?
                .is_none_or(|current| current >= work))
    {
        return Err(invalid(
            "target work requires a targeted fork below the requested work",
            boundary,
        ));
    }
    peak.profile.restore_digest = digest_timings;
    peak.average_peak = average_peak;
    let parent = recovered.receipt.identity.clone();
    let receipt = serde_json::to_value(recovered.receipt)
        .map_err(|error| ResidentFailure::new("INVARIANT", 5, error, boundary))?;
    let restore_nanos = started.elapsed().as_nanos().to_string();
    let boundary = Boundary {
        committed: run.next_pass(),
        durable: Some(run.next_pass()),
        attempted_pass: None,
    };
    peak.averaging = WindowState::decode(&recovered.manifest, &config)
        .map_err(|error| native_failure(error, boundary))?;
    if profile.disable_averaging && peak.averaging.is_some() {
        return Err(invalid(
            "existing averaging window cannot be disabled",
            boundary,
        ));
    }
    if let Some(request) = profile.averaging {
        if peak.averaging.is_some() {
            return Err(invalid(
                "existing averaging window cannot be changed",
                boundary,
            ));
        }
        let warmup_end = profile
            .warmup_epochs
            .checked_mul(run.epoch_passes())
            .and_then(|passes| run.next_pass().checked_add(passes))
            .ok_or_else(|| numeric(boundary))?;
        peak.averaging = Some(
            WindowState::open(request, run.next_pass(), &config, warmup_end, Some(&parent))
                .map_err(|error| ResidentFailure::trainer(error, boundary))?,
        );
        peak.new_averaging_window = true;
    }
    if override_cadence.is_some() && !config.is_local12() && peak.averaging.is_none() {
        return Err(invalid(
            "micro checkpoint cadence override requires an averaging window",
            boundary,
        ));
    }
    peak.sample_host("after-restore", boundary)?;
    peak.durable_pass = boundary.durable;
    if additional_epochs == 0 {
        return finish_report(
            &run,
            &config,
            directory,
            limits,
            started,
            0,
            &recovered.manifest.logical_digest,
            Some(parent),
            None,
            Some(receipt),
            Some(restore_nanos),
            peak,
        );
    }
    let target = additional_epochs
        .checked_mul(config.spec.training.epoch_passes)
        .and_then(|passes| run.next_pass().checked_add(passes))
        .filter(|&pass| pass <= config.identity.stop_after_passes)
        .ok_or_else(|| invalid("resume would exceed the validated schedule", boundary))?;
    event(
        directory,
        &json!({"event":"restore", "next_pass":run.next_pass(), "recovery": receipt,
            "checkpoint_every_epochs": peak.checkpoint_every_epochs}),
        boundary,
    )?;
    execute(
        run,
        &config,
        directory,
        &lock,
        target,
        started,
        Some(parent),
        Some((receipt, restore_nanos)),
        limits,
        workers,
        peak,
    )
}

/// Monotonic time is supplied by the coordinator. A successful save starts
/// a fresh interval; missed deadlines cannot cause a burst of saves.
struct SaveSchedule<C> {
    policy: SavePolicy,
    cadence: u64,
    interval: Option<std::time::Duration>,
    last_save: Instant,
    now: C,
}

impl<C: Fn() -> Instant> SaveSchedule<C> {
    fn new(policy: SavePolicy, cadence: u64, interval_seconds: Option<u64>, now: C) -> Self {
        Self {
            policy,
            cadence,
            interval: interval_seconds.map(std::time::Duration::from_secs),
            last_save: now(),
            now,
        }
    }

    fn due(&self, epoch: u64, final_boundary: bool) -> bool {
        match self.policy {
            SavePolicy::MemoryOnly => false,
            SavePolicy::OnExit => final_boundary,
            SavePolicy::Periodic => final_boundary || epoch.is_multiple_of(self.cadence),
            SavePolicy::Interval => {
                final_boundary
                    || self.interval.is_some_and(|interval| {
                        (self.now)().duration_since(self.last_save) >= interval
                    })
            }
        }
    }

    fn interval_observation(&self) -> Option<Value> {
        self.interval.map(|interval| {
            let elapsed = (self.now)().duration_since(self.last_save);
            json!({
                "target_seconds": interval.as_secs(),
                "elapsed_nanos": elapsed.as_nanos().to_string(),
                "overrun_nanos": elapsed.saturating_sub(interval).as_nanos().to_string()
            })
        })
    }

    fn saved(&mut self) {
        self.last_save = (self.now)();
    }
}

#[derive(Default)]
struct Peak {
    integer_epoch_max: Option<[rinnegan_store::IntegerEpochStats; 4]>,
    f32_epoch_total: Option<[rinnegan_store::F32EpochStats; 4]>,
    cards: usize,
    workers: usize,
    merge: usize,
    configured_workers: u32,
    active_workers: usize,
    peak_active_workers: usize,
    max_queue_depth: usize,
    reduction_micros: u64,
    checkpoint_nanos: u128,
    checkpoint_every_epochs: u64,
    monitor: Option<crate::monitor::HostMonitor>,
    host_sample: Option<crate::monitor::HostSample>,
    forecast: Option<crate::forecast::Forecast>,
    capacity_diagnostic_only: bool,
    profile: InvocationTiming,
    resume_profile: ResumeProfile,
    cache_bytes_per_worker: usize,
    checkpoint_retained_cache_bytes: usize,
    checkpoint_retained_stack_bytes: usize,
    warmup_logical_digest: Option<String>,
    averaging: Option<WindowState>,
    new_averaging_window: bool,
    average_peak: usize,
    stop_file: Option<PathBuf>,
    cooperative_stop: bool,
    checkpoint_bytes_written: u64,
    persistence_extra_other: usize,
    durable_pass: Option<u64>,
    blueprint: Option<Value>,
}

/// Separate coordinator wall time from aggregate worker timings, which overlap.
#[derive(Default, serde::Serialize)]
struct PhaseTiming {
    epochs: u64,
    passes: u64,
    elapsed_nanos: u128,
    active_epoch_nanos: u128,
    logical_digest_nanos: u128,
    canonical_digest_nanos: u128,
    checkpoint_nanos: u128,
    checkpoint_segment_write_nanos: u64,
    checkpoint_segment_encoding_nanos: u64,
    checkpoint_segment_io_nanos: u64,
    checkpoint_segment_sync_nanos: u64,
    checkpoint_segment_offset_order_nanos: u64,
    checkpoint_segment_offset_windows: u64,
    checkpoint_parent_verify_nanos: u64,
    checkpoint_retention_nanos: u64,
    checkpoint_retention_sync_nanos: u64,
    checkpoint_sync_nanos: u64,
    checkpoint_verify_nanos: u64,
    dispatch_micros: u64,
    executor_init_micros: u64,
    reduction_only_micros: u64,
    prepare_micros: u64,
    atomic_commit_micros: u64,
    worker_init_micros: u64,
    queue_wait_micros: u64,
    worker_traversal_micros: u64,
    assignment_micros: u64,
    lookup_micros: u64,
    cache_hits: u64,
    cache_misses: u64,
    cache_evictions: u64,
    deal_cache_hits: u64,
    worker_startups: u64,
    cache_allocations: u64,
    slowest_chunk_micros: u64,
}

impl PhaseTiming {
    fn add_epoch(&mut self, report: &EpochReport) {
        self.dispatch_micros += report.traversal_micros;
        self.executor_init_micros += report.executor_init_micros;
        self.reduction_only_micros += report.reduction_only_micros;
        self.prepare_micros += report.prepare_micros;
        self.atomic_commit_micros += report.atomic_commit_micros;
        self.worker_init_micros += report.worker_init_micros;
        self.queue_wait_micros += report.queue_wait_micros;
        self.worker_traversal_micros += report.worker_traversal_micros;
        self.assignment_micros += report.assignment_micros;
        self.lookup_micros += report.lookup_micros;
        self.cache_hits += report.cache_hits;
        self.cache_misses += report.cache_misses;
        self.cache_evictions += report.cache_evictions;
        self.deal_cache_hits += report.deal_cache_hits;
        self.worker_startups += report.worker_startups as u64;
        self.cache_allocations += report.cache_allocations as u64;
        self.slowest_chunk_micros = self.slowest_chunk_micros.max(report.slowest_chunk_micros);
    }

    fn receipt(&self) -> Value {
        let mut receipt = json!(self);
        receipt["other_nanos"] = json!(
            self.elapsed_nanos
                - self.active_epoch_nanos
                - self.logical_digest_nanos
                - self.checkpoint_nanos
        );
        receipt
    }
}

#[derive(Default)]
struct InvocationTiming {
    startup_nanos: u128,
    admission_nanos: u128,
    restore_nanos: u128,
    restore_digest: DigestTimings,
    executor_teardown_nanos: u128,
    warmup: PhaseTiming,
    timed: PhaseTiming,
}

impl InvocationTiming {
    fn phase(&mut self, warming: bool) -> &mut PhaseTiming {
        if warming {
            &mut self.warmup
        } else {
            &mut self.timed
        }
    }
}

impl Peak {
    fn new(config: &TrainingConfig, boundary: Boundary) -> Result<Self, ResidentFailure> {
        let monitor = if config.certified() {
            Some(
                crate::monitor::HostMonitor::start()
                    .map_err(|error| ResidentFailure::config(error, boundary))?,
            )
        } else {
            None
        };
        Ok(Self {
            monitor,
            checkpoint_every_epochs: config.spec.storage.checkpoint_every_epochs,
            ..Self::default()
        })
    }

    fn sample_host(&mut self, stage: &str, boundary: Boundary) -> Result<(), ResidentFailure> {
        if let Some(monitor) = &mut self.monitor {
            self.host_sample = Some(
                monitor
                    .sample(stage)
                    .map_err(|error| ResidentFailure::config(error, boundary))?,
            );
        }
        Ok(())
    }
}

fn read_capacity_samples(
    directory: &Path,
    durable: u64,
    boundary: Boundary,
) -> Result<Vec<crate::forecast::Sample>, ResidentFailure> {
    let path = directory.join("capacity");
    if !path.exists() {
        return Ok(Vec::new());
    }
    // Retain only the newest five distinct boundaries, selecting the newest
    // observation when an interrupted invocation repeats a boundary.
    let mut latest = std::collections::BTreeMap::new();
    for entry in fs::read_dir(path).map_err(|error| io_failure(error, boundary))? {
        let entry = entry.map_err(|error| io_failure(error, boundary))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pass) = name
            .strip_prefix("pass-")
            .and_then(|name| name.split_once('-'))
            .and_then(|(pass, _)| pass.parse::<u64>().ok())
        else {
            continue;
        };
        if pass > durable {
            continue;
        }
        let replace = latest
            .get(&pass)
            .is_none_or(|(previous, _): &(String, PathBuf)| previous < &name);
        if replace {
            latest.insert(pass, (name, entry.path()));
        }
        if latest.len() > 5 {
            latest.pop_first();
        }
    }
    latest
        .into_iter()
        .map(|(pass, (_, path))| {
            let bytes = read_bounded(&path, 256 << 10)
                .map_err(|error| ResidentFailure::config(error, boundary))?;
            let sample: crate::forecast::Sample = serde_json::from_slice(&bytes)
                .map_err(|error| ResidentFailure::new("CAPACITY", 3, error, boundary))?;
            if sample.next_pass != pass {
                return Err(invalid(
                    "capacity sample boundary differs from filename",
                    boundary,
                ));
            }
            Ok(sample)
        })
        .collect()
}

fn regular_file_credit(path: &Path) -> Option<(u64, u64)> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return None;
    }
    let size = metadata.len();
    #[cfg(unix)]
    let credit = {
        use std::os::unix::fs::MetadataExt;
        // A shared inode is not independently reclaimable. Sparse or
        // compressed files can occupy less than their logical length.
        if metadata.nlink() != 1 {
            0
        } else {
            size.min(metadata.blocks().saturating_mul(512))
        }
    };
    #[cfg(windows)]
    let credit = {
        use std::os::windows::fs::MetadataExt;
        // Exclude reparse points, sparse files and compressed files.
        const NON_DENSE: u32 = 0x200 | 0x400 | 0x800;
        if metadata.file_attributes() & NON_DENSE == 0 {
            size
        } else {
            0
        }
    };
    #[cfg(not(any(unix, windows)))]
    let credit = 0;
    Some((size, credit))
}

fn retained_generation_bytes(directory: &Path, keep: usize) -> io::Result<u64> {
    let path = directory.join(CHECKPOINTS);
    if !path.exists() {
        return Ok(0);
    }
    let mut newest = std::collections::BTreeMap::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(generation) = name
            .strip_prefix("gen-")
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        if generation == 0 || name != format!("gen-{generation:06}") || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let Ok((manifest, _)) = rinnegan_store::codec::read_manifest(&entry.path()) else {
            continue;
        };
        if manifest.generation != generation {
            continue;
        }
        let Some((_, mut credit)) = regular_file_credit(&entry.path().join("manifest.json")) else {
            continue;
        };
        let mut complete = true;
        for segment in &manifest.segments {
            let Some((size, file_credit)) = regular_file_credit(&entry.path().join(&segment.name))
            else {
                complete = false;
                break;
            };
            if size != segment.file_bytes {
                complete = false;
                break;
            }
            credit = credit
                .checked_add(file_credit)
                .ok_or_else(|| io::Error::other("retained generation length overflow"))?;
        }
        if complete {
            newest.insert(generation, credit);
            if newest.len() > keep {
                newest.pop_first();
            }
        }
    }
    newest.values().try_fold(0u64, |sum, &bytes| {
        sum.checked_add(bytes)
            .ok_or_else(|| io::Error::other("retained checkpoint length overflow"))
    })
}

fn capacity_sample(
    run: &ResidentRun,
    directory: &Path,
    config: &TrainingConfig,
    limits: ResidentLimits,
    peak: &Peak,
    boundary: Boundary,
) -> Result<crate::forecast::Sample, ResidentFailure> {
    use crate::forecast::Resource;
    let store = run.store().report_light();
    let mut resources = std::collections::BTreeMap::new();
    let mut add = |name: String, used: u64, limit: u64| {
        resources.insert(name, Resource { used, limit });
    };
    add(
        "payload_slots".into(),
        store.payload_slots as u64,
        limits.payload_slots as u64,
    );
    add(
        "prefix_nodes".into(),
        store.prefix_count as u64,
        limits.prefix_nodes as u64,
    );
    add(
        "prefix_lookup_slots".into(),
        store.prefix_count.saturating_sub(1) as u64,
        limits.prefix_slots as u64,
    );
    for (shard, &used) in store.occupancy.iter().enumerate() {
        add(
            format!("shard_{shard:03}_rows"),
            used as u64,
            ((limits.slots_per_shard as u128 * 8) / 10) as u64,
        );
    }
    for (name, used, limit) in [
        (
            "payload_bytes",
            store.allocated.payload,
            limits.ledger.payload,
        ),
        ("index_bytes", store.allocated.index, limits.ledger.index),
        (
            "history_bytes",
            store.allocated.history,
            limits.ledger.history,
        ),
        (
            "average_bytes",
            store.allocated.average.max(peak.average_peak),
            limits.ledger.average,
        ),
        ("cards_peak_bytes", peak.cards, limits.ledger.cards),
        ("workers_peak_bytes", peak.workers, limits.ledger.workers),
        (
            "merge_peak_bytes",
            peak.merge.max(store.peak_merge),
            limits.ledger.merge,
        ),
        (
            "other_bytes",
            checked_sum(
                &[
                    store.allocated.other,
                    other_allowance(limits, boundary)?,
                    peak.persistence_extra_other,
                ],
                boundary,
            )?,
            limits.ledger.other,
        ),
    ] {
        add(name.into(), used as u64, limit as u64);
    }
    let available = check_floor(directory, config.spec.storage.min_free_bytes, boundary)?;
    let current_disk = available.saturating_sub(config.spec.storage.min_free_bytes);
    // Free space already excludes retained generation files. Credit only
    // existing regular files from the retained generations, once, so the
    // projected retained-and-staging total is comparable with current headroom.
    let retained =
        retained_generation_bytes(directory, config.spec.storage.keep_generations as usize)
            .map_err(|error| io_failure(error, boundary))?;
    let disk_limit = current_disk
        .checked_add(retained)
        .ok_or_else(|| numeric(boundary))?;
    let generation = if config.spec.storage.policy() == SavePolicy::MemoryOnly {
        0
    } else {
        rinnegan_store::codec::forecast_bytes_with_codec(run.store(), config.spec.storage.codec())
            .map_err(|error| native_failure(error, boundary))?
    };
    let staging = generation
        .checked_add(1 << 20)
        .ok_or_else(|| numeric(boundary))?;
    let blueprint_bytes = blueprint_staging_bytes(run, config, boundary)?;
    let disk_used = staging
        .checked_mul(u64::from(config.spec.storage.keep_generations) + 1)
        .and_then(|bytes| bytes.checked_add(blueprint_bytes))
        .ok_or_else(|| numeric(boundary))?;
    add("disk_generations_bytes".into(), disk_used, disk_limit);
    if staging.saturating_add(blueprint_bytes) > current_disk {
        return Err(native_failure(
            NativeError::DiskFloor {
                required: staging
                    .saturating_add(blueprint_bytes)
                    .saturating_add(config.spec.storage.min_free_bytes),
                available,
            },
            boundary,
        ));
    }
    add(
        "process_peak_bytes".into(),
        process_peak().map_err(|error| io_failure(error, boundary))?,
        config.spec.ledger.environment_bytes,
    );
    if config.certified() {
        let host = peak
            .host_sample
            .as_ref()
            .ok_or_else(|| invalid("missing certified host sample", boundary))?;
        let used = host
            .environment_current_bytes
            .or(host.environment_peak_bytes)
            .ok_or_else(|| invalid("missing certified environment charge", boundary))?;
        let limit = host
            .environment_cap_bytes
            .ok_or_else(|| invalid("missing certified environment cap", boundary))?;
        add("environment_charge_bytes".into(), used, limit);
    }
    Ok(crate::forecast::Sample {
        next_pass: run.next_pass(),
        resources,
    })
}

fn record_capacity_sample(
    directory: &Path,
    sample: &crate::forecast::Sample,
    samples: &mut Vec<crate::forecast::Sample>,
    boundary: Boundary,
) -> Result<(), ResidentFailure> {
    let path = directory.join("capacity");
    fs::create_dir_all(&path).map_err(|error| io_failure(error, boundary))?;
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| numeric(boundary))?
        .as_nanos();
    training::write_json(
        &path.join(format!("pass-{:012}-{time:032}.json", sample.next_pass)),
        sample,
    )
    .map_err(|error| lifecycle_failure(error, boundary))?;
    if samples
        .last()
        .is_some_and(|last| last.next_pass == sample.next_pass)
    {
        samples.pop();
    }
    samples.push(sample.clone());
    if samples.len() > 5 {
        samples.remove(0);
    }
    Ok(())
}

fn project(
    samples: &[crate::forecast::Sample],
    requested_passes: u64,
    epoch_passes: u64,
    layout: rinnegan_store::ActionLayoutKind,
    boundary: Boundary,
) -> Result<crate::forecast::Forecast, ResidentFailure> {
    if samples.len() < 5
        || !samples
            .windows(2)
            .all(|pair| pair[0].next_pass < pair[1].next_pass)
    {
        let mut failure = ResidentFailure::new(
            "CAPACITY",
            3,
            "local12 promotion requires four complete measurement intervals",
            boundary,
        );
        failure.receipt["complete_intervals"] = json!(samples.len().saturating_sub(1));
        failure.receipt["safe_diagnostic_passes"] = json!(25 * epoch_passes);
        return Err(failure);
    }
    // Peak-only telemetry is validated against its own reservation. Its
    // short-lived variation is not an occupancy growth rate.
    let mut measurements = samples.to_vec();
    for resource in [
        "cards_peak_bytes",
        "workers_peak_bytes",
        "merge_peak_bytes",
        "other_bytes",
        "process_peak_bytes",
        "environment_charge_bytes",
    ] {
        let max_used = samples
            .iter()
            .filter_map(|sample| sample.resources.get(resource))
            .map(|value| value.used)
            .max();
        if let Some(max_used) = max_used {
            for sample in &mut measurements {
                if let Some(value) = sample.resources.get_mut(resource) {
                    value.used = max_used;
                }
            }
        }
    }
    // External free space can change independently of committed state. Use
    // the latest measured total headroom throughout the historical growth
    // series; preserve actual measurements in the archived receipts.
    if let Some(latest) = samples
        .last()
        .and_then(|sample| sample.resources.get("disk_generations_bytes"))
    {
        for sample in &mut measurements {
            if let Some(value) = sample.resources.get_mut("disk_generations_bytes") {
                value.limit = latest.limit;
            }
        }
    }
    use crate::forecast::GrowthFloor;
    let failure = |error| ResidentFailure::new("CAPACITY", 3, error, boundary);
    let observed = crate::forecast::forecast(&measurements, requested_passes, epoch_passes)
        .map_err(failure)?;
    let shards = observed
        .resources
        .iter()
        .filter(|(name, _)| name.starts_with("shard_") && name.ends_with("_rows"));
    let worst_shard = shards
        .clone()
        .map(|(_, resource)| resource)
        .filter(|resource| resource.slope_numerator > 0)
        .max_by(|a, b| {
            (u128::from(a.slope_numerator) * u128::from(b.slope_denominator))
                .cmp(&(u128::from(b.slope_numerator) * u128::from(a.slope_denominator)))
        });
    let mut floors = std::collections::BTreeMap::new();
    if let Some(worst) = worst_shard {
        for (name, resource) in shards.clone() {
            if resource.slope_numerator == 0 {
                floors.insert(
                    name.clone(),
                    GrowthFloor {
                        numerator: worst.slope_numerator,
                        denominator: worst.slope_denominator,
                        fixed_reserve: 0,
                    },
                );
            }
        }
    }
    let logical = ["payload_slots", "prefix_nodes", "prefix_lookup_slots"];
    // Each independently growing logical resource needs its own positive
    // measurements or a floor established by related measurements. Positive
    // row growth alone does not establish a bound for unobserved prefix growth.
    let mut diagnostic_recommended = logical.iter().any(|name| {
        observed
            .resources
            .get(*name)
            .is_none_or(|resource| resource.slope_numerator == 0)
    }) || observed
        .resources
        .get("rows")
        .is_some_and(|resource| resource.slope_numerator == 0)
        || worst_shard.is_none()
        || (0..256).any(|shard| {
            !observed
                .resources
                .contains_key(&format!("shard_{shard:03}_rows"))
        });
    if layout == rinnegan_store::ActionLayoutKind::Occupied {
        if observed.resources.contains_key("index_bytes") {
            let (numerator, denominator) =
                observed
                    .resources
                    .get("payload_slots")
                    .map_or(Ok((0, 1)), |payload| {
                        let bytes = payload
                            .slope_numerator
                            .checked_mul(2)
                            .ok_or_else(|| numeric(boundary))?;
                        Ok((bytes, payload.slope_denominator))
                    })?;
            // Occupied action codes use two bytes per initialized payload slot.
            // Apply the larger of the measured allocation slope and the payload
            // slope, and always reserve one extra slab for rounding.
            floors.insert(
                "index_bytes".into(),
                GrowthFloor {
                    numerator,
                    denominator,
                    fixed_reserve: 65_536 * 2,
                },
            );
            diagnostic_recommended |= numerator == 0;
        } else {
            diagnostic_recommended = true;
        }
    }
    let mut forecast = if floors.is_empty() {
        observed
    } else {
        crate::forecast::forecast_with_floors(
            &measurements,
            requested_passes,
            epoch_passes,
            &floors,
        )
        .map_err(failure)?
    };
    if diagnostic_recommended {
        let span = 25 * epoch_passes;
        if forecast.safe_passes > span {
            forecast.safe_passes = span;
            forecast.limiting_resource = Some("logical_growth_evidence".into());
        }
        forecast.admitted &= requested_passes <= forecast.safe_passes;
        forecast.diagnostic_recommended = true;
    }
    Ok(forecast)
}

fn forecast_refusal(forecast: &crate::forecast::Forecast, boundary: Boundary) -> ResidentFailure {
    let mut failure = ResidentFailure::new(
        "CAPACITY",
        3,
        "local12 capacity forecast refused requested segment",
        boundary,
    );
    failure.receipt["forecast"] = json!(forecast);
    failure
}

fn admit_workers(
    config: &TrainingConfig,
    limits: ResidentLimits,
    workers: u32,
    boundary: Boundary,
    peak: &mut Peak,
) -> Result<(), ResidentFailure> {
    peak.configured_workers = workers;
    if !config.is_r1() {
        return Ok(());
    }
    if workers == 0 {
        return Err(invalid("workers must be positive", boundary));
    }
    if config.is_local12() && workers > 32 {
        return Err(invalid(
            "local12 supports at most 32 configured workers",
            boundary,
        ));
    }
    let chunks = rinnegan_trainer::epoch::logical_chunks(config.spec.training.epoch_passes)
        .map_err(|error| ResidentFailure::trainer(error, boundary))?;
    let active = (workers as usize).min(chunks);
    peak.cache_bytes_per_worker = peak
        .resume_profile
        .aggregate_cache_bytes
        .map_or(config.limits.cache_bytes, |budget| budget / active);
    let cards_per_worker = checked_sum(
        &[peak.cache_bytes_per_worker, config.model.scratch_bytes()],
        boundary,
    )?;
    let cards = checked_sum(
        &[
            config.model.model_bytes(),
            active
                .checked_mul(cards_per_worker)
                .ok_or_else(|| numeric(boundary))?,
        ],
        boundary,
    )?;
    admit_category("cards", cards, limits.ledger.cards, boundary)?;
    admit_category(
        "workers",
        active * (10 << 20),
        limits.ledger.workers,
        boundary,
    )?;
    admit_category("merge", chunks * (1 << 20), limits.ledger.merge, boundary)?;
    peak.cards = cards;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute(
    mut run: ResidentRun,
    config: &TrainingConfig,
    directory: &Path,
    writer: &WriterLock,
    target: u64,
    started: Instant,
    mut parent: Option<ParentIdentity>,
    recovery: Option<(Value, String)>,
    limits: ResidentLimits,
    workers: u32,
    mut peak: Peak,
) -> Result<Value, ResidentFailure> {
    let first_pass = run.next_pass();
    let mut boundary = Boundary {
        committed: first_pass,
        durable: parent.as_ref().map(|_| first_pass),
        attempted_pass: None,
    };
    let mut saved = None;
    peak.durable_pass = boundary.durable;
    let policy = config.spec.storage.policy();
    let mut save_schedule = SaveSchedule::new(
        policy,
        peak.checkpoint_every_epochs,
        config.spec.storage.save_interval_seconds,
        Instant::now,
    );
    let mut logical = String::new();
    let local12 = config.is_local12();
    let mut samples = if local12 {
        read_capacity_samples(directory, first_pass, boundary)?
    } else {
        Vec::new()
    };
    if local12 && first_pass > 0 && target > 100_032 {
        // Refresh the durable-boundary measurement after restore, before
        // allowing any additional work against potentially changed disk space.
        let sample = capacity_sample(&run, directory, config, limits, &peak, boundary)?;
        record_capacity_sample(directory, &sample, &mut samples, boundary)?;
        let additional = target - first_pass;
        if samples.len() < 5 && additional <= 25 * run.epoch_passes() {
            peak.capacity_diagnostic_only = true;
            event(
                directory,
                &json!({"event": "capacity-diagnostic-interval", "next_pass": first_pass,
                "target_pass": target, "complete_intervals": samples.len().saturating_sub(1)}),
                boundary,
            )?;
        } else {
            let forecast = project(
                &samples,
                additional,
                run.epoch_passes(),
                limits.action_layout,
                boundary,
            )?;
            if !forecast.admitted {
                return Err(forecast_refusal(&forecast, boundary));
            }
            peak.capacity_diagnostic_only |= forecast.diagnostic_recommended;
            peak.forecast = Some(forecast);
        }
    }
    if config.spec.schema == 2 {
        persistence_admission(&run, config, directory, limits, &mut peak, boundary)?;
    }
    let warmup_end = first_pass + peak.resume_profile.warmup_epochs * run.epoch_passes();
    let mut executor = if config.is_r1() {
        let chunks = rinnegan_trainer::epoch::logical_chunks(run.epoch_passes())
            .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        let mut executor = EpochExecutor::new(
            peak.resume_profile
                .worker_variant
                .unwrap_or(WorkerVariant::W0),
            (workers as usize).min(chunks),
            peak.resume_profile.aggregate_cache_bytes,
        )
        .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        if let Some(bytes) = peak.resume_profile.numeric_trace_bytes {
            executor.set_numeric_trace_limit(bytes);
        }
        if let Some(bytes) = peak.resume_profile.choice_trace_bytes {
            executor.set_choice_trace_limit(bytes);
        }
        Some(executor)
    } else {
        None
    };
    // Persist the schedule before any learning can advance. Otherwise a
    // failed first sweep could restore a legacy generation and silently
    // resume without the requested window.
    if run.targeted_identity().is_some() && parent.is_none() {
        logical = run
            .logical_digest()
            .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        let receipt = publish::publish_with_options(
            writer,
            run.store(),
            metadata(&run, config, writer, boundary)?,
            logical.clone(),
            None,
            config.spec.storage.keep_generations as usize,
            config.spec.storage.min_free_bytes,
            free_space,
            &[],
            config.spec.storage.codec(),
        )
        .map_err(|error| native_failure(error, boundary))?;
        parent = Some(receipt.identity.clone());
        boundary.durable = Some(run.next_pass());
        peak.durable_pass = boundary.durable;
        peak.checkpoint_bytes_written = receipt
            .bytes_written
            .checked_add(
                run.targeted_payload_bytes()
                    .map_err(|error| ResidentFailure::trainer(error, boundary))?
                    as u64,
            )
            .ok_or_else(|| numeric(boundary))?;
        saved = Some(receipt);
    }
    if peak.new_averaging_window {
        let window = peak
            .averaging
            .as_ref()
            .ok_or_else(|| invalid("missing new averaging window", boundary))?;
        let mut checkpoint_metadata = metadata(&run, config, writer, boundary)?;
        checkpoint_metadata["averaging_window"] = json!(window);
        logical = run
            .logical_digest()
            .map_err(|error| ResidentFailure::trainer(error, boundary))?;
        let receipt = publish::publish_with_average_blobs(
            writer,
            run.store(),
            checkpoint_metadata,
            logical.clone(),
            parent,
            config.spec.storage.keep_generations as usize,
            config.spec.storage.min_free_bytes,
            free_space,
            &window.references(),
        )
        .map_err(|error| native_failure(error, boundary))?;
        parent = Some(receipt.identity.clone());
        boundary.durable = Some(run.next_pass());
        event(
            directory,
            &json!({"event": "averaging-window-opened", "next_pass": run.next_pass(),
            "receipt": receipt}),
            boundary,
        )?;
        saved = Some(receipt);
    }
    while run.next_pass() < target {
        let epoch_started = Instant::now();
        let warming = run.next_pass() < warmup_end;
        peak.sample_host("epoch", boundary)?;
        let pass = run.next_pass();
        boundary.attempted_pass = Some(pass);
        let active_started = Instant::now();
        let step_report = if let Some(executor) = &mut executor {
            let report = match run.run_epoch_with_executor(
                &config.rules,
                &config.model,
                workers as usize,
                executor,
            ) {
                Ok(report) => report,
                Err(error) => {
                    let mut failure = ResidentFailure::trainer(error, boundary);
                    failure.receipt["attempted_epoch"] =
                        json!(pass / config.spec.training.epoch_passes);
                    if failure.code() == "NUMERIC"
                        && config.regret_format() != rinnegan_store::RegretFormat::F64
                        && boundary.durable != Some(run.next_pass())
                    {
                        // The failed preparation left the preceding committed generation intact.
                        // Retain the old recovery point if publication of that generation fails.
                        let publication = (|| {
                            peak.sample_host("numeric-refusal-checkpoint", boundary)?;
                            let logical = run
                                .logical_digest_timed()
                                .map_err(|error| ResidentFailure::trainer(error, boundary))?
                                .0;
                            publish::publish(
                                writer,
                                run.store(),
                                metadata(&run, config, writer, boundary)?,
                                logical,
                                parent.clone(),
                                config.spec.storage.keep_generations as usize,
                                config.spec.storage.min_free_bytes,
                                free_space,
                            )
                            .map_err(|error| native_failure(error, boundary))
                        })();
                        match publication {
                            Ok(receipt) => {
                                failure.receipt["checkpoint_published"] = json!(true);
                                failure.receipt["last_durable_pass"] = json!(run.next_pass());
                                failure.receipt["potential_lost_passes"] = json!(0);
                                failure.receipt["checkpoint"] = json!(receipt);
                            }
                            Err(error) => failure.receipt["checkpoint_failure"] = error.receipt,
                        }
                    }
                    return Err(failure);
                }
            };
            let active_nanos = active_started.elapsed().as_nanos();
            let phase = peak.profile.phase(warming);
            phase.active_epoch_nanos += active_nanos;
            phase.add_epoch(&report);
            boundary.committed = run.next_pass();
            boundary.attempted_pass = None;
            if let Some(stats) = run.store().integer_epoch_stats() {
                let peak_stats = peak.integer_epoch_max.get_or_insert_with(Default::default);
                for (prior, current) in peak_stats.iter_mut().zip(stats) {
                    prior.max_multiplicity = prior.max_multiplicity.max(current.max_multiplicity);
                    prior.max_increment_magnitude = prior
                        .max_increment_magnitude
                        .max(current.max_increment_magnitude);
                }
            }
            if let Some(stats) = run.store().f32_epoch_stats() {
                let totals = peak.f32_epoch_total.get_or_insert_with(Default::default);
                for (total, current) in totals.iter_mut().zip(stats) {
                    total.absorbed_updates += current.absorbed_updates;
                    total.underflow_updates += current.underflow_updates;
                    total.subnormal_values += current.subnormal_values;
                    total.addition_lost_updates += current.addition_lost_updates;
                    total.absorbed_delta_mass += current.absorbed_delta_mass;
                    total.addition_lost_delta_mass += current.addition_lost_delta_mass;
                    total.underflow_mass += current.underflow_mass;
                }
            }
            if let Some(trace_bytes) = peak.resume_profile.numeric_trace_bytes {
                write_epoch_trace(
                    directory,
                    "numeric-trace",
                    trace_bytes,
                    config.spec.storage.min_free_bytes,
                    &EpochTrace {
                        first_pass: pass,
                        next_pass: run.next_pass(),
                        generation: run.generation(),
                        records: &report.numeric_trace,
                    },
                    boundary,
                )?;
            }
            if let Some(trace_bytes) = peak.resume_profile.choice_trace_bytes {
                write_epoch_trace(
                    directory,
                    "choice-trace",
                    trace_bytes,
                    config.spec.storage.min_free_bytes,
                    &EpochTrace {
                        first_pass: pass,
                        next_pass: run.next_pass(),
                        generation: run.generation(),
                        records: &report.choice_trace,
                    },
                    boundary,
                )?;
                if !report.pruning_examples.is_empty() {
                    write_epoch_trace(
                        directory,
                        "pruning-examples",
                        trace_bytes,
                        config.spec.storage.min_free_bytes,
                        &EpochTrace {
                            first_pass: pass,
                            next_pass: run.next_pass(),
                            generation: run.generation(),
                            records: &report.pruning_examples,
                        },
                        boundary,
                    )?;
                }
                if !report.pruning_full_coverage.is_empty() {
                    write_epoch_trace(
                        directory,
                        "pruning-full-coverage",
                        trace_bytes.min(64 << 10),
                        config.spec.storage.min_free_bytes,
                        &EpochTrace {
                            first_pass: pass,
                            next_pass: run.next_pass(),
                            generation: run.generation(),
                            records: &report.pruning_full_coverage,
                        },
                        boundary,
                    )?;
                }
            }
            peak.workers = peak.workers.max(report.peak_scratch_bytes);
            peak.active_workers = peak.active_workers.max(report.active_workers);
            peak.peak_active_workers = peak.peak_active_workers.max(report.peak_active_workers);
            peak.merge = peak.merge.max(report.merge_bytes);
            peak.cards = peak.cards.max(report.card_bytes);
            peak.max_queue_depth = peak.max_queue_depth.max(report.max_queue_depth);
            peak.reduction_micros = peak
                .reduction_micros
                .checked_add(report.reduction_micros)
                .ok_or_else(|| numeric(boundary))?;
            let mut step = json!({
                "first_pass": report.first_pass, "next_pass": report.next_pass,
                "counters": report.counters,
                "configured_workers": workers,
                "spawned_workers": report.active_workers,
                "active_workers": report.peak_active_workers,
                "max_queue_depth": report.max_queue_depth,
                "completion_order": report.completion_order,
                "trace_digests": report.trace_digests,
                "reduction_micros": report.reduction_micros,
                "traversal_micros": report.traversal_micros,
                "commit_micros": report.commit_micros,
                "slowest_chunk_micros": report.slowest_chunk_micros,
                "chunk_micros": report.chunk_micros,
                "executor_init_micros": report.executor_init_micros,
                "cache_hits": report.cache_hits,
                "cache_misses": report.cache_misses,
                "cache_evictions": report.cache_evictions,
                "deal_cache_hits": report.deal_cache_hits,
                "assignment_micros": report.assignment_micros,
                "lookup_micros": report.lookup_micros,
                "peak_scratch_bytes": report.peak_scratch_bytes,
                "merge_bytes": report.merge_bytes,
                "card_bytes": report.card_bytes,
                "worker_init_micros": report.worker_init_micros,
                "queue_wait_micros": report.queue_wait_micros,
                "worker_traversal_micros": report.worker_traversal_micros,
                "reduction_only_micros": report.reduction_only_micros,
                "prepare_micros": report.prepare_micros,
                "atomic_commit_micros": report.atomic_commit_micros,
                "worker_startups": report.worker_startups,
                "cache_allocations": report.cache_allocations,
            });
            if !report.deal_digests.is_empty() {
                step["deal_digests"] = json!(report.deal_digests);
            }
            step
        } else {
            let mut cache = AssignmentCache::new(config.limits.cache_bytes)
                .map_err(TrainError::from)
                .map_err(|error| ResidentFailure::trainer(error, boundary))?;
            let cards = checked_sum(
                &[
                    config.model.model_bytes(),
                    cache.stats().bytes,
                    config.model.scratch_bytes(),
                ],
                boundary,
            )?;
            admit_category("cards", cards, limits.ledger.cards, boundary)?;
            peak.cards = peak.cards.max(cards);
            let report = run
                .run_pass(&config.rules, &config.model, &mut cache, pass < 6)
                .map_err(|error| ResidentFailure::trainer(error, boundary))?;
            drop(cache);
            peak.profile.phase(warming).active_epoch_nanos += active_started.elapsed().as_nanos();
            boundary.committed = run.next_pass();
            boundary.attempted_pass = None;
            peak.workers = peak.workers.max(report.peak_scratch_bytes);
            if pass < 6 {
                training::write_json(
                    &directory.join(format!("traces/pass-{pass:06}.json")),
                    &report,
                )
                .map_err(|error| lifecycle_failure(error, boundary))?;
            }
            json!({
                "pass": report.pass, "target": report.target, "utility": report.utility,
                "counters": report.counters, "trace_digest": report.trace_digest,
            })
        };
        if let Some(window) = &mut peak.averaging
            && let Some((receipt, average_peak, merge_peak)) =
                window.advance(&run, writer, directory, config, limits, boundary)?
        {
            peak.average_peak = peak.average_peak.max(average_peak);
            peak.merge = peak.merge.max(merge_peak);
            event(directory, &receipt, boundary)?;
            peak.sample_host("after-averaging", boundary)?;
        }
        if let Some(path) = &peak.stop_file {
            peak.cooperative_stop = path
                .try_exists()
                .map_err(|error| io_failure(error, boundary))?;
        }
        if config.spec.schema == 2 {
            persistence_admission(&run, config, directory, limits, &mut peak, boundary)?;
        }
        if let Some(work) = peak.resume_profile.target_action_work {
            peak.cooperative_stop |= run
                .targeted_work()
                .map_err(|error| ResidentFailure::trainer(error, boundary))?
                .is_some_and(|current| current >= work);
        }
        let final_boundary = peak.cooperative_stop || run.next_pass() == target;
        let scheduled = save_schedule.due(
            run.next_pass() / config.spec.training.epoch_passes,
            final_boundary,
        );
        let mut stop = None;
        if local12 && (final_boundary || scheduled || run.generation().is_multiple_of(25)) {
            peak.sample_host("committed-interval", boundary)?;
            let sample = capacity_sample(&run, directory, config, limits, &peak, boundary)?;
            record_capacity_sample(directory, &sample, &mut samples, boundary)?;
            event(
                directory,
                &json!({"event": "capacity", "next_pass": run.next_pass(),
                "store": run.store().report_light(), "epoch": step_report}),
                boundary,
            )?;
            if !peak.cooperative_stop && run.next_pass() < target && samples.len() >= 5 {
                let forecast = project(
                    &samples,
                    target - run.next_pass(),
                    run.epoch_passes(),
                    limits.action_layout,
                    boundary,
                )?;
                peak.capacity_diagnostic_only |= forecast.diagnostic_recommended;
                if !forecast.admitted {
                    stop = Some(forecast.clone());
                }
                event(
                    directory,
                    &json!({"event": "forecast", "next_pass": run.next_pass(), "forecast": forecast}),
                    boundary,
                )?;
                peak.forecast = Some(forecast);
            }
        }
        let warmup_digest =
            warming && run.next_pass() == warmup_end && peak.resume_profile.warmup_digest;
        let observe = config
            .spec
            .storage
            .observation_every_epochs
            .is_some_and(|cadence| {
                final_boundary || (run.next_pass() / run.epoch_passes()).is_multiple_of(cadence)
            });
        if !local12 || final_boundary || scheduled || stop.is_some() || warmup_digest || observe {
            let digest_started = Instant::now();
            let (digest, timings) = run
                .logical_digest_timed()
                .map_err(|error| ResidentFailure::trainer(error, boundary))?;
            logical = digest;
            let phase = peak.profile.phase(warming);
            phase.logical_digest_nanos += digest_started.elapsed().as_nanos();
            phase.canonical_digest_nanos += timings.canonical_nanos;
            if warmup_digest {
                peak.warmup_logical_digest = Some(logical.clone());
            }
            if observe {
                let mut receipt = state_report(&run, &logical);
                receipt["event"] = json!("observation");
                receipt["next_opponent_words"] = json!(next_opponent_words(&run));
                receipt["policy_digest"] = json!(
                    rinnegan_trainer::policy::resident_policy_digest(&run)
                        .map_err(|error| ResidentFailure::new("POLICY", 2, error, boundary))?
                );
                event(directory, &receipt, boundary)?;
            }
            if !local12 {
                let mut diagnostic = state_report(&run, &logical);
                diagnostic["report"] = step_report;
                let path = directory.join(format!("diagnostics/pass-{pass:06}.json"));
                let path = match fs::symlink_metadata(&path) {
                    Ok(_) if config.is_r1() => {
                        // An interrupted publication may leave an observation
                        // for an epoch that must be replayed. Learning state and
                        // ordered traces must agree; execution timings can vary.
                        let prior = read_bounded(&path, DISPLAY_BASE_ALLOWANCE)
                            .map_err(|error| ResidentFailure::config(error, boundary))?;
                        let prior: Value = serde_json::from_slice(&prior).map_err(|error| {
                            ResidentFailure::new("INVARIANT", 5, error, boundary)
                        })?;
                        if prior["logical_digest"] != diagnostic["logical_digest"]
                            || prior["next_pass"] != diagnostic["next_pass"]
                            || prior["report"]["trace_digests"]
                                != diagnostic["report"]["trace_digests"]
                            || prior["report"]["trace_digest"]
                                != diagnostic["report"]["trace_digest"]
                        {
                            return Err(ResidentFailure::new(
                                "INVARIANT",
                                5,
                                "replayed epoch differs from immutable diagnostic",
                                boundary,
                            ));
                        }
                        let attempt = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_err(|_| numeric(boundary))?
                            .as_nanos();
                        directory.join(format!(
                            "diagnostic-retries/pass-{pass:06}-retry-{attempt:032}.json"
                        ))
                    }
                    Ok(_) => path,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => path,
                    Err(error) => return Err(io_failure(error, boundary)),
                };
                training::write_json(&path, &diagnostic)
                    .map_err(|error| lifecycle_failure(error, boundary))?;
            }
        }
        if scheduled || (stop.is_some() && policy != SavePolicy::MemoryOnly) {
            if let Some(executor) = &executor {
                peak.checkpoint_retained_stack_bytes = peak
                    .checkpoint_retained_stack_bytes
                    .max(executor.retained_stack_bytes());
                peak.checkpoint_retained_cache_bytes = peak
                    .checkpoint_retained_cache_bytes
                    .max(executor.retained_cache_bytes());
            }
            peak.sample_host("before-checkpoint", boundary)?;
            peak.merge = peak.merge.max(
                rinnegan_store::codec::segment_scratch_bound(run.store())
                    .map_err(|error| native_failure(error, boundary))?,
            );
            let checkpoint_started = Instant::now();
            let interval_observation = save_schedule.interval_observation();
            let save_failure = |mut failure: ResidentFailure| {
                failure.receipt["operation"] = json!("publish_checkpoint");
                failure
            };
            let mut checkpoint_metadata =
                metadata(&run, config, writer, boundary).map_err(save_failure)?;
            let references = if let Some(window) = &peak.averaging {
                checkpoint_metadata["averaging_window"] = json!(window);
                window.references()
            } else {
                Vec::new()
            };
            let receipt = publish::publish_with_options(
                writer,
                run.store(),
                checkpoint_metadata,
                logical.clone(),
                parent,
                config.spec.storage.keep_generations as usize,
                config
                    .spec
                    .storage
                    .min_free_bytes
                    .checked_add(blueprint_staging_bytes(&run, config, boundary)?)
                    .ok_or_else(|| numeric(boundary))?,
                free_space,
                &references,
                config.spec.storage.codec(),
            )
            .map_err(|error| {
                save_failure(match error {
                    NativeError::Store(
                        error @ (StoreError::Numeric(_)
                        | StoreError::Integer(_)
                        | StoreError::F32(_)),
                    ) => ResidentFailure::store(error, boundary),
                    _ => native_failure(error, boundary),
                })
            })?;
            parent = Some(receipt.identity.clone());
            boundary.durable = Some(run.next_pass());
            peak.durable_pass = boundary.durable;
            let payload_bytes = run
                .targeted_payload_bytes()
                .map_err(|error| ResidentFailure::trainer(error, boundary))?
                as u64;
            peak.checkpoint_bytes_written = peak
                .checkpoint_bytes_written
                .checked_add(receipt.bytes_written)
                .and_then(|bytes| bytes.checked_add(payload_bytes))
                .ok_or_else(|| numeric(boundary))?;
            save_schedule.saved();
            let checkpoint_nanos = checkpoint_started.elapsed().as_nanos();
            let phase = peak.profile.phase(warming);
            phase.checkpoint_nanos += checkpoint_nanos;
            phase.checkpoint_segment_write_nanos += receipt.segment_write_nanos;
            phase.checkpoint_segment_encoding_nanos += receipt.segment_encoding_nanos;
            phase.checkpoint_segment_io_nanos += receipt.segment_io_nanos;
            phase.checkpoint_segment_sync_nanos += receipt.segment_sync_nanos;
            phase.checkpoint_segment_offset_order_nanos += receipt.segment_offset_order_nanos;
            phase.checkpoint_segment_offset_windows += receipt.segment_offset_windows;
            phase.checkpoint_parent_verify_nanos += receipt.parent_verify_nanos;
            phase.checkpoint_retention_nanos += receipt.retention_nanos;
            phase.checkpoint_retention_sync_nanos += receipt.retention_sync_nanos;
            phase.checkpoint_sync_nanos += receipt.sync_nanos;
            phase.checkpoint_verify_nanos += receipt.verify_nanos;
            peak.checkpoint_nanos = peak
                .checkpoint_nanos
                .checked_add(checkpoint_nanos)
                .ok_or_else(|| numeric(boundary))?;
            event(
                directory,
                &json!({
                    "event": "checkpoint", "next_pass": run.next_pass(),
                    "last_durable_pass": boundary.durable, "elapsed_nanos": checkpoint_nanos.to_string(),
                    "logical_digest": logical, "trainer_generation": run.generation(),
                    "interval": interval_observation,
                    "receipt": receipt,
                }),
                boundary,
            ).map_err(|mut failure| {
                failure.receipt["operation"] = json!("write_checkpoint_event");
                failure.receipt["checkpoint_published"] = json!(true);
                failure.receipt["checkpoint"] = json!(receipt);
                failure
            })?;
            saved = Some(receipt);
            peak.sample_host("after-checkpoint", boundary)?;
            if local12 {
                let sample = capacity_sample(&run, directory, config, limits, &peak, boundary)?;
                record_capacity_sample(directory, &sample, &mut samples, boundary)?;
            }
            // A request during checkpoint I/O can stop at the boundary just
            // published, without starting an additional epoch.
            if let Some(path) = &peak.stop_file {
                peak.cooperative_stop |= path
                    .try_exists()
                    .map_err(|error| io_failure(error, boundary))?;
            }
        }
        if let Some(forecast) = stop {
            return Err(forecast_refusal(&forecast, boundary));
        }
        let phase = peak.profile.phase(warming);
        phase.epochs += 1;
        phase.passes += run.next_pass() - pass;
        phase.elapsed_nanos += epoch_started.elapsed().as_nanos();
        if peak.cooperative_stop {
            break;
        }
    }
    let teardown_started = Instant::now();
    drop(executor);
    peak.profile.executor_teardown_nanos = teardown_started.elapsed().as_nanos();
    if config.spec.storage.exports_blueprint() {
        peak.blueprint = Some(
            export_blueprint(&run, config, directory, writer, limits, &logical, boundary).map_err(
                |mut failure| {
                    failure.receipt["operation"] = json!("export_blueprint");
                    failure.receipt["checkpoint_published"] = json!(saved.is_some());
                    failure.receipt["checkpoint"] = json!(saved);
                    failure
                },
            )?,
        );
    }
    let (recovery, restore_nanos) = recovery.map_or((None, None), |(receipt, nanos)| {
        (Some(receipt), Some(nanos))
    });
    finish_report(
        &run,
        config,
        directory,
        limits,
        started,
        run.next_pass() - first_pass,
        &logical,
        parent,
        saved,
        recovery,
        restore_nanos,
        peak,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_report(
    run: &ResidentRun,
    config: &TrainingConfig,
    directory: &Path,
    limits: ResidentLimits,
    started: Instant,
    passes: u64,
    logical: &str,
    parent: Option<ParentIdentity>,
    saved: Option<PublishReceipt>,
    recovery: Option<Value>,
    restore_nanos: Option<String>,
    mut peak: Peak,
) -> Result<Value, ResidentFailure> {
    let boundary = Boundary {
        committed: run.next_pass(),
        durable: peak
            .durable_pass
            .or_else(|| parent.as_ref().map(|_| run.next_pass())),
        attempted_pass: None,
    };
    let finish_started = Instant::now();
    let store = if std::env::var("RINNEGAN_M11_5_BASELINE_PERSISTENCE").as_deref() != Ok("1") {
        if let Some(receipt) = saved
            .as_ref()
            .filter(|receipt| receipt.next_pass == run.next_pass())
        {
            // No epoch can commit between the final save and this report. Use
            // only the independently verified physical digest of that save.
            let mut store = run.metrics_light();
            store.physical_digest.clone_from(&receipt.physical_digest);
            store
        } else {
            run.metrics()
        }
    } else {
        run.metrics()
    };
    let physical_report_nanos = finish_started.elapsed().as_nanos();
    let peak_charge = Ledger {
        average: peak.average_peak.max(store.allocated.average),
        cards: peak.cards.max(config.model.model_bytes()),
        workers: peak.workers.max(store.allocated.workers),
        merge: peak.merge.max(store.peak_merge).max(
            run.store()
                .canonical_scratch_bound()
                .map_err(|error| ResidentFailure::store(error, boundary))?,
        ),
        other: checked_sum(
            &[
                store.allocated.other,
                other_allowance(limits, boundary)?,
                peak.persistence_extra_other,
                run.targeted_extra_memory(),
            ],
            boundary,
        )?,
        ..store.allocated
    };
    limits
        .ledger
        .check(peak_charge)
        .map_err(|error| ResidentFailure::store(error, boundary))?;
    let mut report = state_report(run, logical);
    if let Some(window) = &peak.averaging {
        report["averaging_window"] = json!(window);
        report["average_peak_bytes"] = json!(peak.average_peak);
    }
    report["status"] = json!("ok");
    report["cooperative_stop"] = json!(peak.cooperative_stop);
    report["process_cpu_nanos"] =
        json!(process_cpu_nanos().map_err(|error| io_failure(error, boundary))?);
    report["backend"] = json!(match config.regret_format() {
        rinnegan_store::RegretFormat::F64 if config.spec.training.variant == "R3" => "resident-v5",
        rinnegan_store::RegretFormat::DiscountedF64 => "resident-v4",
        rinnegan_store::RegretFormat::F64 => "resident-v1",
        rinnegan_store::RegretFormat::I32 { .. } => "resident-v2",
        rinnegan_store::RegretFormat::F32 => "resident-v3",
    });
    report["run"] = json!(directory);
    report["passes_this_invocation"] = json!(passes);
    report["last_committed_pass"] = json!(boundary.committed);
    report["last_durable_pass"] = json!(boundary.durable);
    report["potential_lost_passes"] = json!(boundary.potential_lost_passes());
    report["checkpoint_published"] = json!(saved.is_some());
    report["selected_generation"] = json!(
        parent
            .as_ref()
            .map(|id| format!("gen-{:06}", id.generation))
    );
    report["checkpoint"] = json!(saved);
    if config.spec.schema == 2 {
        report["persistence_extra_other_bytes"] = json!(peak.persistence_extra_other);
        report["last_exported_pass"] = peak
            .blueprint
            .as_ref()
            .map_or(Value::Null, |v| v["next_pass"].clone());
        report["blueprint"] = json!(peak.blueprint);
        report["checkpoint_bytes_written"] = json!(peak.checkpoint_bytes_written);
        report["save_policy"] = json!(config.spec.storage.policy());
    }
    report["recovery"] = json!(recovery);
    report["native_state_digest"] = json!(store.physical_digest);
    report["store"] = json!(store);
    if let Some(range) = run
        .store()
        .integer_range_diagnostics()
        .map_err(|error| ResidentFailure::store(error, boundary))?
    {
        report["integer_range"] = json!(range);
        report["integer_epoch_max_this_invocation"] = json!(peak.integer_epoch_max);
    }
    if config.regret_format() == rinnegan_store::RegretFormat::F32 {
        report["f32_epoch_total_this_invocation"] = json!(peak.f32_epoch_total);
    }
    report["peak_category_charge"] = json!(peak_charge);
    report["experiment_fingerprint"] = json!(config.spec.experiment_fingerprint);
    report["qualification"] = json!(config.spec.host);
    report["os_process_peak_bytes"] =
        json!(process_peak().map_err(|error| io_failure(error, boundary))?);
    report["timings"] = json!({
        "elapsed_nanos": started.elapsed().as_nanos().to_string(),
        "restore_nanos": restore_nanos,
    });
    report["timings"]["warmup"] = peak.profile.warmup.receipt();
    report["timings"]["timed"] = peak.profile.timed.receipt();
    report["warmup_logical_digest"] = json!(peak.warmup_logical_digest);
    if config.is_r1() {
        report["reservations"] = json!(limits.ledger);
        report["configured_workers"] = json!(peak.configured_workers);
        report["worker_variant"] = json!(format!(
            "{:?}",
            peak.resume_profile
                .worker_variant
                .unwrap_or(WorkerVariant::W0)
        ));
        report["cache_bytes_per_worker"] = json!(peak.cache_bytes_per_worker);
        report["aggregate_cache_bytes"] = json!(peak.cache_bytes_per_worker * peak.active_workers);
        report["checkpoint_retained_cache_bytes"] = json!(peak.checkpoint_retained_cache_bytes);
        report["checkpoint_retained_stack_bytes"] = json!(peak.checkpoint_retained_stack_bytes);
        report["spawned_workers"] = json!(peak.active_workers);
        report["active_workers"] = json!(peak.peak_active_workers);
        report["max_queue_depth"] = json!(peak.max_queue_depth);
        report["timings"]["reduction_micros"] = json!(peak.reduction_micros);
        report["timings"]["checkpoint_nanos"] = json!(peak.checkpoint_nanos.to_string());
    }
    if config.is_local12() {
        report["certified_profile"] = json!(config.certified());
        report["checkpoint_every_epochs"] = json!(peak.checkpoint_every_epochs);
        report["completed_passes"] = json!(run.next_pass());
        report["missing_passes"] = json!(0);
        report["duplicate_passes"] = json!(0);
        report["dropped_updates"] = json!(0);
        report["next_opponent_words"] = json!(next_opponent_words(run));
        report["resident_geometry"] = json!(config.spec.resident_geometry);
        report["forecast"] = json!(peak.forecast);
        report["capacity_diagnostic_only"] = json!(peak.capacity_diagnostic_only);
        peak.sample_host("finish", boundary)?;
        if let Some(monitor) = &peak.monitor {
            report["host_monitor"] = json!(
                monitor
                    .receipt()
                    .map_err(|error| ResidentFailure::config(error, boundary))?
            );
        }
    }
    let finish_nanos = finish_started.elapsed().as_nanos();
    let elapsed = started.elapsed().as_nanos();
    let pre_training_nanos = elapsed
        - peak.profile.startup_nanos
        - peak.profile.admission_nanos
        - peak.profile.restore_nanos
        - peak.profile.warmup.elapsed_nanos
        - peak.profile.timed.elapsed_nanos
        - peak.profile.executor_teardown_nanos
        - finish_nanos;
    report["timings"]["profile"] = json!({
        "elapsed_nanos": elapsed,
        "restore_digest": peak.profile.restore_digest,
        "startup_nanos": peak.profile.startup_nanos,
        "admission_nanos": peak.profile.admission_nanos,
        "restore_nanos": peak.profile.restore_nanos,
        "pre_training_nanos": pre_training_nanos,
        "warmup_nanos": peak.profile.warmup.elapsed_nanos,
        "timed_nanos": peak.profile.timed.elapsed_nanos,
        "executor_teardown_nanos": peak.profile.executor_teardown_nanos,
        "finish_nanos": finish_nanos,
        "finish_physical_report_nanos": physical_report_nanos,
    });
    Ok(report)
}

pub(super) fn convert(source: &Path, config_path: &Path) -> Result<Value, ResidentFailure> {
    let boundary = Boundary::default();
    let _source_reader = WriterLock::acquire_reader(source).map_err(lock_error)?;
    let source_config = resident_training_config(&source.join(SNAPSHOT))
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    if source_config.regret_format() != rinnegan_store::RegretFormat::F64
        || !source_config.is_r1()
        || source_config.learning_variant() != LearningVariant::R1
    {
        return Err(invalid(
            "conversion requires a verified f64 R1 source",
            boundary,
        ));
    }
    let source_limits = make_limits(&source_config, &ResidentOptions::default(), boundary)?;
    other_allowance(source_limits, boundary)?;
    let mut source_peak = Peak::new(&source_config, boundary)?;
    source_peak.sample_host("before-conversion-source-restore", boundary)?;
    let recovered = recover_run(source, &source_config, source_limits)?;
    if recovered.value.0.targeted_identity().is_some() {
        return Err(invalid(
            "diagnostic conversion excludes targeted forks",
            boundary,
        ));
    }
    let source_metadata = state_metadata(&recovered.manifest, &source_config)
        .map_err(|error| native_failure(error, boundary))?
        .clone();
    let source_identity = source_config.identity;
    let source_reference_limits = source_config.limits;
    let source_epoch_passes = source_config.spec.training.epoch_passes;
    let source_namespace = namespace_with_buckets(source_identity, source_config.buckets())
        .map_err(|error| ResidentFailure::trainer(error, boundary))?;
    let source_digest = recovered.receipt.identity.manifest_digest.clone();
    let source_generation = recovered.receipt.identity.generation;
    let source_pass = recovered.receipt.next_pass;
    let source_trainer_generation = recovered.value.0.generation();
    drop(recovered);
    drop(source_config);
    let config = resident_training_config(config_path)
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    let format = config.regret_format();
    if !matches!(
        format,
        rinnegan_store::RegretFormat::I32 { .. } | rinnegan_store::RegretFormat::F32
    ) {
        return Err(invalid(
            "conversion destination must configure i32 or f32",
            boundary,
        ));
    }
    if config.spec.training.diagnostic_source.as_deref() != Some(source_digest.as_str())
        || config.limits != source_reference_limits
        || config.spec.training.epoch_passes != source_epoch_passes
    {
        return Err(invalid(
            "conversion destination source, limits or schedule mismatch",
            boundary,
        ));
    }
    let mut expected = source_identity;
    expected.experiment = config.identity.experiment;
    if config.identity != expected {
        return Err(invalid(
            "conversion destination learning identity mismatch",
            boundary,
        ));
    }
    let limits = make_limits(&config, &ResidentOptions::default(), boundary)?;
    other_allowance(limits, boundary)?;
    let mut peak = Peak::new(&config, boundary)?;
    peak.sample_host("before-conversion-restore", boundary)?;
    let generation_path = source
        .join(CHECKPOINTS)
        .join(format!("gen-{source_generation:06}"));
    let (store, drift) = match format {
        rinnegan_store::RegretFormat::I32 { units_per_chip } => {
            rinnegan_store::codec::convert_verified_f64_segments(
                &generation_path,
                &source_digest,
                source_namespace,
                limits,
                units_per_chip,
            )
        }
        rinnegan_store::RegretFormat::F32 => {
            rinnegan_store::codec::convert_verified_f64_segments_to_f32(
                &generation_path,
                &source_digest,
                source_namespace,
                limits,
            )
        }
        rinnegan_store::RegretFormat::F64 | rinnegan_store::RegretFormat::DiscountedF64 => {
            unreachable!("checked conversion destination")
        }
    }
    .map_err(|error| native_failure(error, boundary))?;
    let run = ResidentRun::from_diagnostic_conversion(
        store,
        &source_metadata,
        source_identity,
        config.identity,
        config.limits,
        limits,
        &config.rules,
        config.buckets(),
    )
    .map_err(|error| ResidentFailure::trainer(error, boundary))?;
    let boundary = Boundary {
        committed: run.next_pass(),
        durable: None,
        attempted_pass: None,
    };
    let ancestor = config
        .run_root
        .ancestors()
        .find(|ancestor| ancestor.is_dir())
        .ok_or_else(|| invalid("conversion run root has no existing parent", boundary))?;
    check_floor(ancestor, config.spec.storage.min_free_bytes, boundary)?;
    let directory = config.run_root.join(&config.spec.run_id);
    fs::create_dir_all(&config.run_root)
        .and_then(|_| fs::create_dir(&directory))
        .map_err(|error| io_failure(error, boundary))?;
    let writer = WriterLock::acquire(&directory).map_err(lock_error)?;
    training::snapshot_inputs(&directory, &config)
        .map_err(|error| lifecycle_failure(error, boundary))?;
    let format_marker = match format {
        rinnegan_store::RegretFormat::F64 | rinnegan_store::RegretFormat::DiscountedF64 => {
            unreachable!("checked conversion destination")
        }
        rinnegan_store::RegretFormat::I32 { .. } => INTEGER_FORMAT,
        rinnegan_store::RegretFormat::F32 => F32_FORMAT,
    };
    training::write_new_exact(&directory.join(FORMAT_FILE), format_marker)
        .map_err(|error| lifecycle_failure(error, boundary))?;
    let resolved = config
        .snapshot_toml
        .replace("../cards/manifest.json", "cards/manifest.json")
        .replace("run_root = \"../..\"", "run_root = \"..\"");
    training::write_new_exact(&directory.join("resolved.toml"), resolved.as_bytes())
        .map_err(|error| lifecycle_failure(error, boundary))?;
    let logical = run
        .logical_digest_timed()
        .map_err(|error| ResidentFailure::trainer(error, boundary))?
        .0;
    let provenance = json!({
        "source_manifest_digest": source_digest,
        "source_storage_generation": source_generation,
        "source_trainer_generation": source_trainer_generation,
        "source_next_pass": source_pass,
        "conversion_drift": drift,
    });
    let mut trainer_metadata = metadata(&run, &config, &writer, boundary)?;
    trainer_metadata["diagnostic_conversion"] = provenance.clone();
    training::write_json(&directory.join("conversion.json"), &provenance)
        .map_err(|error| lifecycle_failure(error, boundary))?;
    peak.sample_host("before-conversion-publication", boundary)?;
    let receipt = publish::publish(
        &writer,
        run.store(),
        trainer_metadata,
        logical.clone(),
        None,
        config.spec.storage.keep_generations as usize,
        config.spec.storage.min_free_bytes,
        free_space,
    )
    .map_err(|error| native_failure(error, boundary))?;
    Ok(json!({
        "status": "ok", "run": directory, "logical_digest": logical,
        "checkpoint": receipt, "last_committed_pass": run.next_pass(),
        "last_durable_pass": run.next_pass(), "diagnostic_conversion": provenance,
    }))
}

pub(super) fn prune_calibrate(directory: &Path) -> Result<Value, ResidentFailure> {
    use rinnegan_trainer::pruning::{PruningReason, classify, inspect_successor};
    let boundary = Boundary::default();
    let _reader = WriterLock::acquire_reader(directory).map_err(lock_error)?;
    let config = resident_training_config(&directory.join(SNAPSHOT))
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    if config.learning_variant() != LearningVariant::R1
        || !config.is_local12()
        || config.identity.seed != 17
        || config.regret_format() != rinnegan_store::RegretFormat::F64
        || config.spec.training.epoch_passes != 96
    {
        return Err(invalid(
            "calibration requires seed-17 local12 f64 R1 at 96-pass epochs",
            boundary,
        ));
    }
    let limits = make_limits(&config, &ResidentOptions::default(), boundary)?;
    other_allowance(limits, boundary)?;
    let mut peak = Peak::new(&config, boundary)?;
    peak.sample_host("before-calibration-restore", boundary)?;
    let recovered = recover_run(directory, &config, limits)?;
    let run = recovered.value.0;
    let boundary = Boundary {
        committed: run.next_pass(),
        durable: Some(run.next_pass()),
        attempted_pass: None,
    };
    if run.next_pass() != 9_216 {
        return Err(invalid(
            "calibration requires the exact 9216-pass warmup boundary",
            boundary,
        ));
    }
    let scratch = run
        .store()
        .canonical_scratch_bound()
        .map_err(|error| ResidentFailure::store(error, boundary))?;
    let mut values = Vec::new();
    let maximum = run.store().payload_slots();
    let capacity_bytes = maximum
        .checked_mul(size_of::<f64>())
        .ok_or_else(|| numeric(boundary))?;
    admit_category(
        "merge",
        checked_sum(&[scratch, capacity_bytes, 64 << 10], boundary)?,
        limits.ledger.merge,
        boundary,
    )?;
    values
        .try_reserve_exact(maximum)
        .map_err(|_| invalid("calibration reservation failed", boundary))?;
    let actual_bytes = values
        .capacity()
        .checked_mul(size_of::<f64>())
        .ok_or_else(|| numeric(boundary))?;
    admit_category(
        "merge",
        checked_sum(&[scratch, actual_bytes, 64 << 10], boundary)?,
        limits.ledger.merge,
        boundary,
    )?;
    let mut input = blake3::Hasher::new();
    input.update(b"r3-calibration-negative-eligible-v1\0");
    input.update(recovered.manifest.logical_digest.as_bytes());
    run.stream_numeric_rows(|row| {
        let uniform = row.probability_bits.windows(2).all(|p| p[0] == p[1]);
        if uniform || row.key.street == rinnegan_game::Street::River {
            return Ok(());
        }
        let state = rinnegan_trainer::adapter::replay_state(row.key, &config.rules)?;
        for (index, action) in row.actions.iter().enumerate() {
            let regret = f64::from_bits(row.raw_regret_bits[index]);
            // Calibration considers every strictly negative otherwise eligible slot.
            // A zero threshold excludes nonnegative regrets using the same
            // protection classifier the actual selective traversal uses.
            if classify(
                row.key.street,
                true,
                uniform,
                f64::from_bits(row.probability_bits[index]),
                regret,
                0.0,
            ) != PruningReason::Eligible
            {
                continue;
            }
            let successor = rinnegan_game::apply(&state, row.key.actor, *action)?;
            if inspect_successor(&successor) != PruningReason::Eligible {
                continue;
            }
            if values.len() == maximum {
                return Err(TrainError::Limit("calibration candidate capacity"));
            }
            let encoded = serde_json::to_vec(&(row.key, index, row.raw_regret_bits[index]))?;
            input.update(&(encoded.len() as u64).to_le_bytes());
            input.update(&encoded);
            values.push(regret);
        }
        Ok(())
    })
    .map_err(|error| ResidentFailure::trainer(error, boundary))?;
    values.sort_unstable_by(f64::total_cmp);
    peak.sample_host("after-calibration", boundary)?;
    let input_digest = input.finalize().to_hex().to_string();
    let mut report = json!({
        "status": if values.is_empty() { "insufficient-evidence" } else { "ok" },
        "count": values.len(),
        "source_pass": run.next_pass(),
        "source_logical_digest": recovered.manifest.logical_digest,
        "source_manifest_digest": recovered.receipt.identity.manifest_digest,
        "input_digest": input_digest,
        "charged_merge_bytes": checked_sum(&[scratch, actual_bytes, 64 << 10], boundary)?,
        "os_process_peak_bytes": process_peak().map_err(|error| io_failure(error, boundary))?,
    });
    if let Some(last) = values.len().checked_sub(1) {
        let q = |index: usize| json!({"value": values[index], "bits": format!("{:016x}", values[index].to_bits())});
        let quartile = last / 4;
        report["threshold_bits"] = json!(format!("{:016x}", values[quartile].to_bits()));
        report["threshold_chips"] = json!(values[quartile]);
        report["quantiles"] = json!({"min": q(0), "q1": q(quartile), "median": q(last / 2), "q3": q(last - last.div_ceil(4)), "max": q(last)});
    }
    Ok(report)
}

fn drift_failure(
    error: rinnegan_trainer::drift::DriftError,
    boundary: Boundary,
) -> ResidentFailure {
    use rinnegan_trainer::drift::DriftError;
    match error {
        DriftError::Capacity => ResidentFailure::new("CAPACITY", 3, error, boundary),
        DriftError::Io(error) => io_failure(error, boundary),
        DriftError::Train(error) => ResidentFailure::trainer(error, boundary),
        DriftError::Store(error) => ResidentFailure::store(error, boundary),
        _ => ResidentFailure::new("DRIFT", 2, error, boundary),
    }
}

pub(super) fn drift(
    reference: &Path,
    candidate: &Path,
    output: &Path,
    probes: Option<&Path>,
) -> Result<Value, ResidentFailure> {
    use rinnegan_trainer::drift::{compare_sidecars, compare_sidecars_weighted, export_sidecar};
    let boundary = Boundary::default();
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp = tempfile::tempdir_in(parent).map_err(|error| io_failure(error, boundary))?;
    let reference_path = temp.path().join("reference.rows");
    let candidate_path = temp.path().join("candidate.rows");
    let mut budget = usize::MAX;
    let mut analysis_peak = None;
    for (run_path, sidecar) in [(reference, &reference_path), (candidate, &candidate_path)] {
        let _reader = WriterLock::acquire_reader(run_path).map_err(lock_error)?;
        let config = resident_training_config(&run_path.join(SNAPSHOT))
            .map_err(|error| ResidentFailure::config(error, boundary))?;
        let limits = make_limits(&config, &ResidentOptions::default(), boundary)?;
        let other = other_allowance(limits, boundary)?;
        let mut peak = Peak::new(&config, boundary)?;
        peak.sample_host("before-drift-restore", boundary)?;
        let recovered = recover_run(run_path, &config, limits)?;
        let run = recovered.value.0;
        let scratch = 256 << 10;
        admit_category(
            "other",
            checked_sum(
                &[run.store().report_light().allocated.other, other, scratch],
                boundary,
            )?,
            limits.ledger.other,
            boundary,
        )?;
        let available = check_floor(parent, config.spec.storage.min_free_bytes, boundary)?;
        export_sidecar(
            &run,
            sidecar,
            available - config.spec.storage.min_free_bytes,
            scratch,
        )
        .map_err(|error| drift_failure(error, boundary))?;
        peak.sample_host("after-drift-sidecar", boundary)?;
        budget = budget.min(bytes(config.spec.ledger.internal_bytes, boundary)?);
        analysis_peak = Some(peak);
    }
    let mut peak = analysis_peak.expect("two verified sources");
    peak.sample_host("before-drift-comparison", boundary)?;
    let budget = budget.saturating_sub(8 << 20);
    let mut report = match probes {
        Some(path) => compare_sidecars_weighted(&reference_path, &candidate_path, path, budget),
        None => compare_sidecars(&reference_path, &candidate_path, budget),
    }
    .map_err(|error| drift_failure(error, boundary))?;
    peak.sample_host("after-drift-comparison", boundary)?;
    // Preserve immutable source paths and sidecar checksums in the receipt.
    // The verified analysis sidecars were temporary scratch.
    report.reference.path = reference.to_path_buf();
    report.candidate.path = candidate.to_path_buf();
    let result = serde_json::to_value(report)
        .map_err(|error| ResidentFailure::new("INVARIANT", 5, error, boundary))?;
    let output_name = output
        .file_name()
        .ok_or_else(|| invalid("missing drift output filename", boundary))?;
    training::write_json(&parent.join(output_name), &result)
        .map_err(|error| lifecycle_failure(error, boundary))?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate(
    config_path: &Path,
    opponent_config_path: &Path,
    focal_path: &Path,
    opponent_path: &Path,
    seed: u64,
    blocks: u64,
    output: &Path,
    probe_output: Option<&Path>,
    visit_output: Option<&Path>,
) -> Result<Value, ResidentFailure> {
    use rinnegan_trainer::{
        drift::ProbeCollector, policy::load_indexed_policy_with_average_budget,
        simulate::evaluate_frozen_lineup_with_visits,
    };
    let boundary = Boundary::default();
    if blocks == 0 {
        return Err(invalid(
            "evaluation requires at least one duplicate-deal block",
            boundary,
        ));
    }
    let policy_failure = |error| match error {
        PolicyError::Capacity => ResidentFailure::new("CAPACITY", 3, error, boundary),
        PolicyError::Io(error) => io_failure(error, boundary),
        _ => ResidentFailure::new("POLICY", 2, error, boundary),
    };
    let opponent_config = resident_training_config(opponent_config_path)
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    let opponent_identity = opponent_config.identity;
    let opponent_limits = opponent_config.limits;
    let opponent_buckets = opponent_config.buckets();
    let opponent_format = opponent_config.regret_format();
    let opponent_average_budget = bytes(
        opponent_config.spec.ledger.reservations.average_bytes,
        boundary,
    )?;
    drop(opponent_config);
    let config = resident_training_config(config_path)
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    let mut peak = Peak::new(&config, boundary)?;
    peak.sample_host("before-analysis-allocation", boundary)?;
    if config.identity.rules != opponent_identity.rules
        || config.identity.menu != opponent_identity.menu
        || config.identity.artifact != opponent_identity.artifact
        || config.buckets() != opponent_buckets
    {
        return Err(invalid("evaluation policy environments differ", boundary));
    }
    let cache_bytes = config.limits.cache_bytes;
    let non_policy = checked_sum(
        &[
            config.model.model_bytes(),
            config.model.scratch_bytes(),
            cache_bytes,
            config
                .limits
                .scratch_bytes
                .max(opponent_limits.scratch_bytes),
            8 << 20,
        ],
        boundary,
    )?;
    let total = bytes(config.spec.ledger.internal_bytes, boundary)?;
    admit_category("analysis", non_policy, total, boundary)?;
    let probe_budget = if probe_output.is_some() { total / 4 } else { 0 };
    let policy_budget = total
        .checked_sub(checked_sum(&[non_policy, probe_budget], boundary)?)
        .ok_or_else(|| {
            ResidentFailure::new(
                "CAPACITY",
                3,
                "analysis and probe grants exceed ledger",
                boundary,
            )
        })?;
    let focal = load_indexed_policy_with_average_budget(
        focal_path,
        &config.identity,
        &config.limits,
        config.buckets(),
        policy_budget,
        bytes(config.spec.ledger.reservations.average_bytes, boundary)?,
    )
    .map_err(policy_failure)?;
    peak.sample_host("after-focal-policy-load", boundary)?;
    let opponent = load_indexed_policy_with_average_budget(
        opponent_path,
        &opponent_identity,
        &opponent_limits,
        opponent_buckets,
        policy_budget.saturating_sub(focal.retained_bytes()),
        opponent_average_budget,
    )
    .map_err(policy_failure)?;
    if focal.regret_format() != config.regret_format()
        || opponent.regret_format() != opponent_format
    {
        return Err(invalid(
            "evaluation policy and configured regret format differ",
            boundary,
        ));
    }
    let charge = checked_sum(
        &[
            non_policy,
            probe_budget,
            focal.retained_bytes(),
            opponent.retained_bytes(),
        ],
        boundary,
    )?;
    admit_category("analysis", charge, total, boundary)?;
    peak.sample_host("after-opponent-policy-load", boundary)?;
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let required = config
        .spec
        .storage
        .min_free_bytes
        .checked_add(blocks.checked_mul(4096).ok_or_else(|| numeric(boundary))?)
        .ok_or_else(|| numeric(boundary))?;
    check_floor(parent, required, boundary)?;
    let mut file =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| io_failure(error, boundary))?;
    let mut probe_collector = probe_output
        .map(|_| {
            ProbeCollector::new(
                config.identity,
                focal.source_boundary(),
                config.buckets(),
                focal.policy_digest(),
                seed,
                0,
                blocks,
                probe_budget,
            )
        })
        .transpose()
        .map_err(|error| drift_failure(error, boundary))?;
    let mut visit_file = visit_output
        .map(|path| {
            let parent = path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let available = check_floor(parent, required, boundary)?;
            let file = tempfile::NamedTempFile::new_in(parent)
                .map_err(|error| io_failure(error, boundary))?;
            Ok::<_, ResidentFailure>((file, available - required, 0u64))
        })
        .transpose()?;
    let mut admission_failure = None;
    let mut probe_failure = None;
    let result = evaluate_frozen_lineup_with_visits(
        &focal,
        &opponent,
        &config.rules,
        &config.model,
        seed,
        0,
        blocks,
        cache_bytes,
        |block| {
            if block.block.is_multiple_of(250)
                && let Err(error) = peak.sample_host("evaluation-block", boundary)
            {
                admission_failure = Some(error);
                return Err(PolicyError::Capacity);
            }
            serde_json::to_writer(&mut file, block)
                .map_err(|error| PolicyError::Io(io::Error::other(error)))?;
            file.write_all(b"\n")?;
            Ok(())
        },
        |visit| {
            if let Some(collector) = &mut probe_collector
                && let Err(error) = collector.observe(visit)
            {
                probe_failure = Some(error);
                return Err(PolicyError::Capacity);
            }
            if let Some((file, budget, written)) = &mut visit_file {
                let record = json!({
                    "block": visit.block, "focal_seat": visit.focal_seat,
                    "actor": visit.actor, "street": visit.street,
                    "actor_draw": visit.actor_draw, "ordinal": visit.ordinal,
                    "action": visit.lookup.actions[visit.ordinal],
                    "lookup": visit.lookup,
                });
                let encoded = serde_json::to_vec(&record)
                    .map_err(|error| PolicyError::Io(io::Error::other(error)))?;
                let next = written
                    .checked_add(encoded.len() as u64 + 1)
                    .ok_or(PolicyError::Capacity)?;
                if next > *budget {
                    return Err(PolicyError::Capacity);
                }
                file.write_all(&encoded)?;
                file.write_all(b"\n")?;
                *written = next;
            }
            Ok(())
        },
    );
    if let Some(error) = probe_failure {
        return Err(drift_failure(error, boundary));
    }
    if let Some(error) = admission_failure {
        return Err(error);
    }
    result.map_err(policy_failure)?;
    let visits = match (visit_file, visit_output) {
        (Some((file, _, written)), Some(path)) => {
            file.as_file()
                .sync_all()
                .map_err(|error| io_failure(error, boundary))?;
            file.persist_noclobber(path)
                .map_err(|error| io_failure(error.error, boundary))?;
            Some(json!({"path":path,"bytes":written}))
        }
        _ => None,
    };
    let probe_receipt = match (probe_collector, probe_output) {
        (Some(collector), Some(path)) => {
            let parent = path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let available = check_floor(parent, config.spec.storage.min_free_bytes, boundary)?;
            Some(
                collector
                    .publish(path, available - config.spec.storage.min_free_bytes)
                    .map_err(|error| drift_failure(error, boundary))?,
            )
        }
        _ => None,
    };
    file.as_file()
        .sync_all()
        .map_err(|error| io_failure(error, boundary))?;
    check_floor(parent, config.spec.storage.min_free_bytes, boundary)?;
    file.persist_noclobber(output)
        .map_err(|error| io_failure(error.error, boundary))?;
    Ok(json!({
        "status": "ok", "seed": seed, "blocks": blocks, "seat_rotations": 6,
        "focal_policy_digest": focal.policy_digest(),
        "opponent_policy_digest": opponent.policy_digest(),
        "focal_boundary": focal.source_boundary(), "opponent_boundary": opponent.source_boundary(),
        "focal_retained_bytes": focal.retained_bytes(), "opponent_retained_bytes": opponent.retained_bytes(),
        "analysis_charged_bytes": charge, "analysis_budget_bytes": total,
        "probe": probe_receipt,
        "visits": visits,
        "output": output, "os_process_peak_bytes": process_peak().map_err(|error| io_failure(error, boundary))?,
    }))
}

pub(crate) fn export(
    directory: &Path,
    policy_id: &str,
    output: Option<&Path>,
    semantic_digest: bool,
) -> Result<Value, ResidentFailure> {
    let started = Instant::now();
    let _reader = WriterLock::acquire_reader(directory).map_err(lock_error)?;
    let boundary = Boundary::default();
    let config = resident_training_config(&directory.join(SNAPSHOT))
        .map_err(|error| ResidentFailure::config(error, boundary))?;
    if policy_id != "current-v1" && config.learning_variant() != LearningVariant::R1 {
        return Err(invalid(
            "averaged policy export is unsupported with R2 or R3",
            boundary,
        ));
    }
    let limits = make_limits(&config, &ResidentOptions::default(), boundary)?;
    other_allowance(limits, boundary)?;
    let mut peak = Peak::new(&config, boundary)?;
    peak.sample_host("before-restore-for-export", boundary)?;
    let recovered = recover_run(directory, &config, limits)?;
    let (run, _, average_peak) = recovered.value;
    let boundary = Boundary {
        committed: run.next_pass(),
        durable: Some(run.next_pass()),
        attempted_pass: None,
    };
    peak.sample_host("before-export", boundary)?;
    let default = directory.join(match policy_id {
        "current-v1" => "policy.f32.bin",
        "pf-sampled-v1" => "policy.pf-sampled-v1.f32.bin",
        "snapshot-v1" => "policy.snapshot-v1.f32.bin",
        "combined-v1" => "policy.combined-v1.f32.bin",
        _ => return Err(invalid("unknown policy export ID", boundary)),
    });
    let path = output.unwrap_or(&default);
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let output_parent = fs::canonicalize(parent).map_err(|error| io_failure(error, boundary))?;
    let checkpoints = fs::canonicalize(directory.join(CHECKPOINTS))
        .map_err(|error| io_failure(error, boundary))?;
    if output_parent.starts_with(&checkpoints)
        || output_parent.starts_with(
            directory
                .join("averaging")
                .canonicalize()
                .unwrap_or_else(|_| directory.join("averaging")),
        )
    {
        return Err(invalid(
            "policy output cannot modify the checkpoint directory",
            boundary,
        ));
    }
    let destination = output_parent.join(
        path.file_name()
            .ok_or_else(|| invalid("missing policy output filename", boundary))?,
    );
    use rinnegan_trainer::policy::AveragePolicyMode;
    let receipt = if policy_id == "current-v1" {
        export_resident_policy(&destination, &run).map_err(|error| match error {
            PolicyError::Capacity => ResidentFailure::new("CAPACITY", 3, error, boundary),
            PolicyError::Io(error) => io_failure(error, boundary),
            _ => ResidentFailure::new("POLICY", 2, error, boundary),
        })?
    } else {
        let mode = match policy_id {
            "pf-sampled-v1" => AveragePolicyMode::PreflopOnly,
            "snapshot-v1" => AveragePolicyMode::PostflopOnly,
            "combined-v1" => AveragePolicyMode::Combined,
            _ => unreachable!("validated policy ID"),
        };
        let window = WindowState::decode(&recovered.manifest, &config)
            .map_err(|error| native_failure(error, boundary))?
            .ok_or_else(|| invalid("requested average is unavailable", boundary))?;
        window.export(mode, directory, &destination, &run, limits, boundary)?
    };
    let mut result = serde_json::to_value(receipt)
        .map_err(|error| ResidentFailure::new("INVARIANT", 5, error, boundary))?;
    result["path"] = json!(path);
    if semantic_digest && run.is_r1() {
        result["semantic_digest"] = json!(
            run.semantic_digest()
                .map_err(|error| ResidentFailure::trainer(error, boundary))?
        );
        if let LearningVariant::R3(parameters) = run.learning_variant() {
            let first = parameters
                .warmup_epochs
                .checked_mul(run.epoch_passes())
                .ok_or_else(|| numeric(boundary))?
                .min(run.next_pass());
            result["full_opportunity_gaps_post_warmup"] = json!(
                rinnegan_trainer::pruning::full_opportunity_gaps(
                    parameters,
                    config.identity.seed,
                    first,
                    run.next_pass(),
                )
                .map_err(|error| ResidentFailure::trainer(error, boundary))?
            );
        }
    }
    result["selected_generation"] =
        json!(format!("gen-{:06}", recovered.receipt.identity.generation));
    result["recovery"] = json!(recovered.receipt);
    if recovered.manifest.trainer.get("averaging_window").is_some() {
        result["average_restore_peak_bytes"] = json!(average_peak);
    }
    if config.is_local12() {
        peak.sample_host("after-export", boundary)?;
        result["certified_profile"] = json!(config.certified());
        result["os_process_peak_bytes"] =
            json!(process_peak().map_err(|error| io_failure(error, boundary))?);
        result["elapsed_nanos"] = json!(started.elapsed().as_nanos().to_string());
        if let Some(monitor) = &peak.monitor {
            result["host_monitor"] = json!(
                monitor
                    .receipt()
                    .map_err(|error| ResidentFailure::config(error, boundary))?
            );
        }
    }
    Ok(result)
}

#[cfg(target_os = "linux")]
fn free_space(path: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statvfs(path)?;
    stat.f_bavail
        .checked_mul(stat.f_frsize)
        .ok_or_else(|| io::Error::other("free disk byte count overflow"))
}

#[cfg(target_os = "windows")]
fn free_space(path: &Path) -> io::Result<u64> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let absolute = fs::canonicalize(path)?;
    let mut path: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "embedded path NUL",
        ));
    }
    path.push(0);
    let mut available = 0u64;
    // SAFETY: path is a NUL-terminated UTF-16 string; only the available-byte
    // output is requested, and points to an initialized u64.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

#[cfg(target_os = "linux")]
fn process_peak() -> io::Result<u64> {
    let status = fs::read_to_string("/proc/self/status")?;
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| io::Error::other("missing process high-water mark"))?;
    kib.checked_mul(1024)
        .ok_or_else(|| io::Error::other("process high-water overflow"))
}

#[cfg(target_os = "windows")]
fn process_peak() -> io::Result<u64> {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    // SAFETY: PROCESS_MEMORY_COUNTERS contains only integers and the current
    // process pseudo-handle is valid for GetProcessMemoryInfo.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let bytes = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    counters.cb = bytes;
    if unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, bytes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counters.PeakWorkingSetSize as u64)
}

#[cfg(target_os = "linux")]
fn process_cpu_nanos() -> io::Result<u64> {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    let secs = u64::try_from(time.tv_sec).map_err(io::Error::other)?;
    let nanos = u64::try_from(time.tv_nsec).map_err(io::Error::other)?;
    secs.checked_mul(1_000_000_000)
        .and_then(|value| value.checked_add(nanos))
        .ok_or_else(|| io::Error::other("process CPU time overflow"))
}

#[cfg(target_os = "windows")]
fn process_cpu_nanos() -> io::Result<u64> {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: the pseudo-handle is valid; each FILETIME output has writable storage.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let ticks =
        |value: FILETIME| (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime);
    ticks(kernel)
        .checked_add(ticks(user))
        .and_then(|value| value.checked_mul(100))
        .ok_or_else(|| io::Error::other("process CPU time overflow"))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn process_cpu_nanos() -> io::Result<u64> {
    Err(io::Error::other("process CPU probing unsupported"))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn free_space(_: &Path) -> io::Result<u64> {
    Err(io::Error::other("disk space probing unsupported"))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn process_peak() -> io::Result<u64> {
    Err(io::Error::other("process memory probing unsupported"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn interval_schedule_coalesces_deadlines() {
        use super::{SavePolicy, SaveSchedule};
        use std::{
            cell::Cell,
            time::{Duration, Instant},
        };
        let now = Cell::new(Instant::now());
        let mut schedule = SaveSchedule::new(SavePolicy::Interval, 1, Some(2), || now.get());
        assert!(!schedule.due(1, false));
        now.set(now.get() + Duration::from_secs(3));
        assert!(schedule.due(2, false));
        assert!(schedule.due(2, true));
        schedule.saved();
        assert!(!schedule.due(3, false));
        now.set(now.get() + Duration::from_secs(6));
        assert!(schedule.due(4, false));
        schedule.saved();
        assert!(!schedule.due(5, false));
    }

    #[test]
    fn timing_boundaries() {
        let phase = super::PhaseTiming {
            epochs: 100,
            passes: 38_400,
            elapsed_nanos: 1000,
            active_epoch_nanos: 500,
            logical_digest_nanos: 200,
            checkpoint_nanos: 250,
            worker_traversal_micros: 4_000,
            ..Default::default()
        };
        let receipt = phase.receipt();
        assert_eq!(receipt["other_nanos"], 50);
        assert_eq!(receipt["passes"], 38_400);
        assert_eq!(receipt["worker_traversal_micros"], 4_000);
    }

    use super::*;
    use crate::forecast::{Resource, Sample};

    #[test]
    fn flat_shards_and_occupied_index_receive_measured_growth_floors() {
        let samples: Vec<_> = (0..5)
            .map(|index| {
                let resource = |used, limit| Resource { used, limit };
                Sample {
                    next_pass: index * 96,
                    resources: [
                        ("shard_000_rows".into(), resource(10 + 10 * index, 1000)),
                        ("shard_001_rows".into(), resource(90, 100)),
                        ("payload_slots".into(), resource(100 + 20 * index, 1000)),
                        ("prefix_nodes".into(), resource(100, 1000)),
                        ("prefix_lookup_slots".into(), resource(99, 2000)),
                        ("index_bytes".into(), resource(1_000_000, 2_000_000)),
                    ]
                    .into(),
                }
            })
            .collect();
        let boundary = Boundary::default();
        let forecast = project(
            &samples,
            96,
            96,
            rinnegan_store::ActionLayoutKind::Occupied,
            boundary,
        )
        .unwrap();
        assert!(!forecast.admitted);
        assert_eq!(
            forecast.limiting_resource.as_deref(),
            Some("shard_001_rows")
        );
        let shard = &forecast.resources["shard_001_rows"];
        assert_eq!(shard.observed_slope_numerator, 0);
        assert_eq!((shard.slope_numerator, shard.slope_denominator), (10, 96));
        assert_eq!(shard.projected, 102);
        let occupied = &forecast.resources["index_bytes"];
        assert_eq!(occupied.observed_slope_numerator, 0);
        assert_eq!(
            (occupied.slope_numerator, occupied.slope_denominator),
            (40, 96)
        );
        assert_eq!(occupied.fixed_growth_reserve, 131_072);
        assert_eq!(occupied.projected, 1_131_120);

        let flat: Vec<_> = samples
            .iter()
            .map(|sample| Sample {
                next_pass: sample.next_pass,
                resources: samples[4].resources.clone(),
            })
            .collect();
        let long = project(
            &flat,
            26 * 96,
            96,
            rinnegan_store::ActionLayoutKind::Compact,
            boundary,
        )
        .unwrap();
        assert!(!long.admitted && long.diagnostic_recommended);
        assert_eq!(long.safe_passes, 25 * 96);
        let short = project(
            &flat,
            25 * 96,
            96,
            rinnegan_store::ActionLayoutKind::Compact,
            boundary,
        )
        .unwrap();
        assert!(short.admitted && short.diagnostic_recommended);
        assert_eq!(short.resources["index_bytes"].slope_numerator, 0);
    }

    #[test]
    fn independent_flat_resources_and_positive_occupied_index_slope_are_conservative() {
        let mut samples: Vec<_> = (0..5)
            .map(|index| {
                let resource = |used, limit| Resource { used, limit };
                let mut resources = std::collections::BTreeMap::from([
                    ("payload_slots".into(), resource(100 + 20 * index, 100000)),
                    ("prefix_nodes".into(), resource(100, 100000)),
                    ("prefix_lookup_slots".into(), resource(99, 200000)),
                    ("rows".into(), resource(2500 + 100 * index, 100000)),
                    (
                        "index_bytes".into(),
                        resource(1_000_000 + 10 * index, 20_000_000),
                    ),
                ]);
                for shard in 0..256 {
                    resources.insert(
                        format!("shard_{shard:03}_rows"),
                        resource(10 + index, 100000),
                    );
                }
                Sample {
                    next_pass: index * 96,
                    resources,
                }
            })
            .collect();
        let boundary = Boundary::default();
        let forecast = project(
            &samples,
            26 * 96,
            96,
            rinnegan_store::ActionLayoutKind::Occupied,
            boundary,
        )
        .unwrap();
        assert!(!forecast.admitted && forecast.diagnostic_recommended);
        assert_eq!(forecast.safe_passes, 25 * 96);
        assert_eq!(
            forecast.resources["index_bytes"].observed_slope_numerator,
            10
        );
        assert_eq!(forecast.resources["index_bytes"].slope_numerator, 40);
        assert_eq!(
            forecast.resources["index_bytes"].fixed_growth_reserve,
            131_072
        );
        for (index, sample) in samples.iter_mut().enumerate() {
            sample.resources.get_mut("prefix_nodes").unwrap().used += index as u64;
            sample
                .resources
                .get_mut("prefix_lookup_slots")
                .unwrap()
                .used += index as u64;
            sample.resources.get_mut("index_bytes").unwrap().used += 100 * index as u64;
        }
        let forecast = project(
            &samples,
            26 * 96,
            96,
            rinnegan_store::ActionLayoutKind::Occupied,
            boundary,
        )
        .unwrap();
        assert!(forecast.admitted && !forecast.diagnostic_recommended);
        assert_eq!(forecast.resources["index_bytes"].slope_numerator, 110);
        assert_eq!(
            forecast.resources["index_bytes"].fixed_growth_reserve,
            131_072
        );
        for sample in &mut samples {
            sample.resources.get_mut("rows").unwrap().used = 2900;
        }
        let forecast = project(
            &samples,
            26 * 96,
            96,
            rinnegan_store::ActionLayoutKind::Compact,
            boundary,
        )
        .unwrap();
        assert!(!forecast.admitted && forecast.diagnostic_recommended);
    }

    #[test]
    fn promotion_requires_four_intervals_and_current_disk_headroom() {
        let mut samples: Vec<_> = (0..5)
            .map(|index| Sample {
                next_pass: index * 96,
                resources: [
                    (
                        "disk_generations_bytes".into(),
                        Resource {
                            used: 100 + 10 * index,
                            limit: 1_000,
                        },
                    ),
                    (
                        "workers_peak_bytes".into(),
                        Resource {
                            used: index * 20,
                            limit: 100,
                        },
                    ),
                ]
                .into(),
            })
            .collect();
        let boundary = Boundary::default();
        assert!(
            project(
                &samples[..4],
                192,
                96,
                rinnegan_store::ActionLayoutKind::Wide,
                boundary
            )
            .is_err()
        );
        assert!(
            project(
                &samples,
                192,
                96,
                rinnegan_store::ActionLayoutKind::Wide,
                boundary
            )
            .unwrap()
            .admitted
        );
        // The generation size trend is unchanged. Another process consumed
        // free space since the previous interval and the new limit now blocks
        // promotion while retaining the current generation.
        samples[4]
            .resources
            .get_mut("disk_generations_bytes")
            .unwrap()
            .limit = 155;
        let refused = project(
            &samples,
            192,
            96,
            rinnegan_store::ActionLayoutKind::Wide,
            boundary,
        )
        .unwrap();
        assert!(!refused.admitted);
        assert_eq!(
            refused.limiting_resource.as_deref(),
            Some("disk_generations_bytes")
        );
        assert_eq!(refused.resources["disk_generations_bytes"].projected, 164);
        assert_eq!(refused.resources["workers_peak_bytes"].slope_numerator, 0);
    }
}
