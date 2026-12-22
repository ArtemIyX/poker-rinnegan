//! Micro R0 command lifecycle. The trainer owns committed state and codecs.
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use rinnegan_abstraction::cache::AssignmentCache;
use rinnegan_trainer::{
    SerialRun, TrainError,
    digest::logical_digest,
    micro_io::{load_checkpoint, load_checkpoint_with_receipt, save_checkpoint},
    policy::export_policy,
    simulate::play as simulate_play,
};
use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::config::{ConfigError, TrainingConfig, read_bounded, training_config};

pub(crate) const SNAPSHOT: &str = "config/micro-r0.toml";
const RULES: &str = "config/rules/sixmax-v1.toml";
const CARD_MANIFEST: &str = "cards/manifest.json";
pub(crate) const CHECKPOINTS: &str = "checkpoints";
const COMPONENT_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum LifecycleError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Trainer(#[from] TrainError),
    #[error("checkpoint operation failed: {0}")]
    Checkpoint(String),
    #[error("policy operation failed: {0}")]
    Policy(String),
    #[error(transparent)]
    Resident(#[from] crate::resident::ResidentFailure),
    #[error("receipt serialization failed: {0}")]
    Receipt(#[from] serde_json::Error),
}

impl LifecycleError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Config(error) => error.exit_code(),
            Self::Resident(error) => error.exit_code(),
            Self::Io(_) => 4,
            Self::Trainer(TrainError::Limit(_) | TrainError::ResourceCapacity { .. }) => 3,
            Self::Trainer(TrainError::Io(_)) => 4,
            Self::Trainer(_) | Self::Receipt(_) => 5,
            Self::Checkpoint(_) | Self::Policy(_) => 2,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(error) => error.code(),
            Self::Resident(error) => error.code(),
            Self::Io(_) | Self::Trainer(TrainError::Io(_)) => "IO",
            Self::Trainer(TrainError::Limit(_) | TrainError::ResourceCapacity { .. }) => {
                "RESOURCE_LIMIT"
            }
            Self::Trainer(_) => "TRAIN",
            Self::Receipt(_) => "INVARIANT",
            Self::Checkpoint(_) => "CHECKPOINT",
            Self::Policy(_) => "POLICY",
        }
    }
}

fn checkpoint(error: impl std::fmt::Display) -> LifecycleError {
    LifecycleError::Checkpoint(error.to_string())
}

fn policy(error: impl std::fmt::Display) -> LifecycleError {
    LifecycleError::Policy(error.to_string())
}

use rinnegan_store::publish::WriterLock;

fn acquire_writer(run: &Path) -> Result<WriterLock, LifecycleError> {
    WriterLock::acquire(run).map_err(|error| crate::resident::native::lock_error(error).into())
}

// The platform's rename API needs a normalized absolute destination. On
// Windows canonicalizing the existing parent also supplies its extended-length
// path prefix, which protects long hashed artifact filenames during persistence.
fn immutable_destination(path: &Path) -> Result<(PathBuf, PathBuf), LifecycleError> {
    let parent = path
        .parent()
        .ok_or_else(|| ConfigError::invalid("missing output parent"))?;
    let name = path
        .file_name()
        .ok_or_else(|| ConfigError::invalid("missing output filename"))?;
    fs::create_dir_all(parent)?;
    let parent = fs::canonicalize(parent)?;
    let destination = parent.join(name);
    Ok((parent, destination))
}

/// Write one immutable trace or diagnostic. An interrupted writer may leave
/// already-published evidence for a pass that was not checkpointed. Retry only
/// accepts identical bytes from deterministic recomputation.
pub(crate) fn write_new_exact(path: &Path, bytes: &[u8]) -> Result<(), LifecycleError> {
    let (parent, destination) = immutable_destination(path)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(&destination) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            if read_bounded(path, bytes.len())? == bytes {
                Ok(())
            } else {
                Err(ConfigError::invalid(format!(
                    "existing immutable receipt differs: {}",
                    path.display()
                ))
                .into())
            }
        }
        Err(error) => Err(error.error.into()),
    }
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), LifecycleError> {
    let (parent, destination) = immutable_destination(path)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    {
        let mut writer = BufWriter::new(temporary.as_file_mut());
        serde_json::to_writer(&mut writer, value)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(&destination) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Compare retry output without allocating another serialized trace.
            let mut first = File::open(path)?;
            let mut second = error.file.reopen()?;
            let mut remaining = second.metadata()?.len();
            if first.metadata()?.len() != remaining {
                return Err(ConfigError::invalid(format!(
                    "existing immutable receipt differs: {}",
                    path.display()
                ))
                .into());
            }
            let mut left = [0u8; 8192];
            let mut right = [0u8; 8192];
            while remaining != 0 {
                let read = usize::try_from(remaining.min(left.len() as u64))
                    .expect("chunk limited by array capacity");
                first.read_exact(&mut left[..read])?;
                second.read_exact(&mut right[..read])?;
                if left[..read] != right[..read] {
                    return Err(ConfigError::invalid(format!(
                        "existing immutable receipt differs: {}",
                        path.display()
                    ))
                    .into());
                }
                remaining -= read as u64;
            }
            Ok(())
        }
        Err(error) => Err(error.error.into()),
    }
}

/// A portable snapshot keeps the exact config inputs and required model files
/// independent of the original fixture paths. Revalidate the copied artifact
/// and rules before installing any trainer state.
pub(crate) fn snapshot_inputs(run: &Path, config: &TrainingConfig) -> Result<(), LifecycleError> {
    write_new_exact(&run.join(SNAPSHOT), config.snapshot_toml.as_bytes())?;
    write_new_exact(
        &run.join(RULES),
        &read_bounded(&config.rules_path, 256 * 1024)?,
    )?;

    let parent = config
        .manifest_path
        .parent()
        .ok_or_else(|| ConfigError::invalid("missing artifact parent"))?;
    let manifest = read_bounded(&config.manifest_path, 256 * 1024)?;
    if *blake3::hash(&manifest).as_bytes() != config.identity.artifact {
        return Err(ConfigError::invalid("card manifest changed after validation").into());
    }
    let output = run.join(CARD_MANIFEST);
    let cards_dir = output.parent().expect("fixed fixture path has a parent");
    for street in &config.model.manifest().streets {
        let component = Path::new(&street.component);
        let bytes = read_bounded(&parent.join(component), COMPONENT_LIMIT)?;
        if blake3::hash(&bytes).to_hex().as_str() != street.component_hash {
            return Err(ConfigError::invalid("card component changed after validation").into());
        }
        write_new_exact(&cards_dir.join(component), &bytes)?;
    }
    write_new_exact(&output, &manifest)?;
    Ok(())
}

fn snapshot(run: &Path, config: &TrainingConfig) -> Result<TrainingConfig, LifecycleError> {
    snapshot_inputs(run, config)?;
    let copy = training_config(&run.join(SNAPSHOT))?;
    if copy.identity != config.identity || copy.limits != config.limits {
        return Err(ConfigError::invalid("snapshotted experiment identity differs").into());
    }
    Ok(copy)
}

fn state_report(run: &SerialRun) -> Result<Value, LifecycleError> {
    Ok(json!({
        "next_pass": run.next_pass,
        "seat_passes": run.seat_passes,
        "logical_digest": logical_digest(run).map_err(checkpoint)?,
        "counters": run.counters,
        "rows": run.rows.len(),
        "next_deal": run.next_deal().canonical_bytes(),
    }))
}

fn finish_report(
    run: &SerialRun,
    directory: &Path,
    config: &TrainingConfig,
    started: Instant,
    passes_this_invocation: u64,
    checkpoint_receipt: Value,
) -> Result<Value, LifecycleError> {
    let mut report = state_report(run)?;
    report["status"] = json!("ok");
    report["run"] = json!(directory);
    report["experiment_fingerprint"] = json!(config.spec.experiment_fingerprint);
    report["card_artifact_identity"] = json!(
        blake3::Hash::from(config.identity.artifact)
            .to_hex()
            .to_string()
    );
    report["resolved"] = json!({
        "identity": config.identity,
        "fingerprint_schema": config.spec.fingerprint_schema,
        "rules": config.spec.rules_fingerprint,
        "menu": config.spec.menu,
        "menu_digest": config.spec.menu_digest,
        "chance": config.spec.chance,
        "algorithm": config.spec.training.algorithm,
        "variant": config.spec.training.variant,
        "estimator": "serial-micro-r0-v1",
        "limits": config.limits,
        "ledger": config.spec.ledger,
        "schedule": config.spec.schedule,
    });
    report["qualification"] = json!(config.spec.host);
    report["checkpoint"] = checkpoint_receipt;
    report["passes_this_invocation"] = json!(passes_this_invocation);
    report["timings"] = json!({"elapsed_nanos": started.elapsed().as_nanos().to_string()});
    Ok(report)
}

fn execute(
    mut run: SerialRun,
    directory: &Path,
    config: &TrainingConfig,
    target: u64,
    started: Instant,
) -> Result<Value, LifecycleError> {
    let previous = run.next_pass;
    let mut saved = None;
    while run.next_pass < target {
        let pass = run.next_pass;
        // A fresh cache per pass is bounded and keeps physical cache statistics
        // reproducible at restart boundaries. Within each pass it is reused over branches.
        let mut cache = AssignmentCache::new(run.limits.cache_bytes).map_err(TrainError::from)?;
        let report = run.run_pass(&config.rules, &config.model, &mut cache, pass < 6)?;
        if pass < 6 {
            write_json(
                &directory.join(format!("traces/pass-{pass:06}.json")),
                &report,
            )?;
        }
        let mut record = state_report(&run)?;
        record["report"] = json!({
            "pass": report.pass,
            "target": report.target,
            "utility": report.utility,
            "counters": report.counters,
            "map": report.map,
            "peak_scratch_bytes": report.peak_scratch_bytes,
            "trace_digest": report.trace_digest,
        });
        write_json(
            &directory.join(format!("diagnostics/pass-{pass:06}.json")),
            &record,
        )?;
        if run.next_pass == target
            || run
                .next_pass
                .is_multiple_of(config.spec.storage.checkpoint_every_epochs)
        {
            saved = Some(serde_json::to_value(
                save_checkpoint(&directory.join(CHECKPOINTS), &run).map_err(checkpoint)?,
            )?);
        }
    }
    let receipt = saved.ok_or_else(|| checkpoint("missing committed checkpoint"))?;
    finish_report(&run, directory, config, started, target - previous, receipt)
}

pub fn train(config_path: &Path, until_pass: Option<u64>) -> Result<Value, LifecycleError> {
    let started = Instant::now();
    let config = training_config(config_path)?;
    let stop = config.identity.stop_after_passes;
    let target = until_pass.unwrap_or(stop);
    if target == 0 || target > stop {
        return Err(
            ConfigError::invalid("until-pass must be within the validated schedule").into(),
        );
    }
    let run = SerialRun::new(config.identity, config.limits)?;
    let directory = config.run_root.join(&config.spec.run_id);
    fs::create_dir_all(&config.run_root)?;
    // New runs require an unused directory; never replace existing learning state.
    fs::create_dir(&directory)?;
    let _writer = acquire_writer(&directory)?;
    let copy = snapshot(&directory, &config)?;
    execute(run, &directory, &copy, target, started)
}

fn read_checkpoint(directory: &Path, config: &TrainingConfig) -> Result<SerialRun, LifecycleError> {
    load_checkpoint(
        &directory.join(CHECKPOINTS),
        &config.identity,
        &config.limits,
    )
    .map_err(checkpoint)
}

pub fn resume(directory: &Path, additional_epochs: u64) -> Result<Value, LifecycleError> {
    resume_with_workers(directory, additional_epochs, None)
}

pub fn resume_with_workers(
    directory: &Path,
    additional_epochs: u64,
    workers: Option<u32>,
) -> Result<Value, LifecycleError> {
    resume_with_options(directory, additional_epochs, workers, None)
}

pub fn resume_with_options(
    directory: &Path,
    additional_epochs: u64,
    workers: Option<u32>,
    checkpoint_every_epochs: Option<u64>,
) -> Result<Value, LifecycleError> {
    resume_profiled(
        directory,
        additional_epochs,
        workers,
        checkpoint_every_epochs,
        ResumeProfile::default(),
    )
}

/// Invocation-only profiling choices. None changes the checkpoint's learning identity.
#[derive(Clone, Copy, Default, Debug)]
pub struct ResumeProfile {
    pub warmup_epochs: u64,
    pub warmup_digest: bool,
    pub worker_variant: Option<rinnegan_trainer::epoch::WorkerVariant>,
    pub aggregate_cache_bytes: Option<usize>,
    pub numeric_trace_bytes: Option<usize>,
    pub choice_trace_bytes: Option<usize>,
    pub averaging: Option<rinnegan_trainer::averaging_window::AverageSchedule>,
    pub disable_averaging: bool,
    pub target_action_work: Option<u64>,
}

impl ResumeProfile {
    pub(crate) fn requested(self) -> bool {
        self.warmup_epochs != 0
            || self.warmup_digest
            || self.worker_variant.is_some()
            || self.aggregate_cache_bytes.is_some()
            || self.numeric_trace_bytes.is_some()
            || self.choice_trace_bytes.is_some()
            || self.averaging.is_some()
    }
}

pub fn resume_profiled(
    directory: &Path,
    additional_epochs: u64,
    workers: Option<u32>,
    checkpoint_every_epochs: Option<u64>,
    profile: ResumeProfile,
) -> Result<Value, LifecycleError> {
    resume_profiled_with_stop(
        directory,
        additional_epochs,
        workers,
        checkpoint_every_epochs,
        profile,
        None,
    )
}

pub fn resume_profiled_with_stop(
    directory: &Path,
    additional_epochs: u64,
    workers: Option<u32>,
    checkpoint_every_epochs: Option<u64>,
    profile: ResumeProfile,
    stop_file: Option<&Path>,
) -> Result<Value, LifecycleError> {
    if stop_file.is_some() && additional_epochs == 0 {
        return Err(ConfigError::invalid("stop file requires mutable continuation").into());
    }
    if crate::resident::native::is_native(directory)? {
        return Ok(crate::resident::native::resume(
            directory,
            additional_epochs,
            workers,
            checkpoint_every_epochs,
            profile,
            stop_file,
        )?);
    }
    if stop_file.is_some() {
        return Err(ConfigError::invalid("stop file requires native checkpoint mode").into());
    }
    if profile.requested() || profile.target_action_work.is_some() {
        return Err(
            ConfigError::invalid("profiling overrides require mutable R1 continuation").into(),
        );
    }
    if checkpoint_every_epochs.is_some() {
        return Err(ConfigError::invalid(
            "checkpoint cadence override requires mutable local12 continuation",
        )
        .into());
    }
    if workers.is_some() {
        return Err(
            ConfigError::invalid("worker override requires mutable R1 continuation").into(),
        );
    }
    let started = Instant::now();
    let config = training_config(&directory.join(SNAPSHOT))?;
    // A verification-only resume is entirely read-only.
    if additional_epochs == 0 {
        let _reader =
            WriterLock::acquire_reader(directory).map_err(crate::resident::native::lock_error)?;
        let (run, receipt) = load_checkpoint_with_receipt(
            &directory.join(CHECKPOINTS),
            &config.identity,
            &config.limits,
        )
        .map_err(checkpoint)?;
        return finish_report(
            &run,
            directory,
            &config,
            started,
            0,
            serde_json::to_value(receipt)?,
        );
    }
    let _writer = acquire_writer(directory)?;
    let run = read_checkpoint(directory, &config)?;
    let target = run
        .next_pass
        .checked_add(additional_epochs)
        .filter(|&p| p <= config.identity.stop_after_passes)
        .ok_or_else(|| ConfigError::invalid("resume would exceed the validated schedule"))?;
    execute(run, directory, &config, target, started)
}

pub fn export(
    directory: &Path,
    policy_id: &str,
    encoding: &str,
    output: Option<&Path>,
) -> Result<Value, LifecycleError> {
    export_with_semantic_digest(directory, policy_id, encoding, output, false)
}

pub fn export_with_semantic_digest(
    directory: &Path,
    policy_id: &str,
    encoding: &str,
    output: Option<&Path>,
    semantic_digest: bool,
) -> Result<Value, LifecycleError> {
    if encoding != "f32" {
        return Err(ConfigError::invalid("policy export requires f32 encoding").into());
    }
    if crate::resident::native::is_native(directory)? {
        return Ok(crate::resident::native::export(
            directory,
            policy_id,
            output,
            semantic_digest,
        )?);
    }
    if semantic_digest {
        return Err(
            ConfigError::invalid("semantic digest requires native epoch checkpoint").into(),
        );
    }
    if policy_id != "current-v1" {
        return Err(ConfigError::invalid("reference export requires current-v1").into());
    }
    let _reader =
        WriterLock::acquire_reader(directory).map_err(crate::resident::native::lock_error)?;
    let config = training_config(&directory.join(SNAPSHOT))?;
    let run = read_checkpoint(directory, &config)?;
    let default = directory.join("policy.f32.bin");
    let path = output.unwrap_or(&default);
    let receipt = export_policy(path, &run).map_err(policy)?;
    Ok(serde_json::to_value(receipt)?)
}

pub fn play(
    config_path: &Path,
    policy_path: &Path,
    seed: u64,
    deal_index: u64,
) -> Result<Value, LifecycleError> {
    let config = crate::config::resident_training_config(config_path)?;
    let reader = rinnegan_trainer::policy::load_policy_with_average_budget(
        policy_path,
        &config.identity,
        &config.limits,
        config.buckets(),
        usize::try_from(config.spec.ledger.reservations.average_bytes)
            .map_err(|_| ConfigError::invalid("averaging inference budget"))?,
    )
    .map_err(policy)?;
    if reader.regret_format() != config.regret_format() {
        return Err(ConfigError::invalid("policy and configured regret format differ").into());
    }
    let report =
        simulate_play(&reader, &config.rules, &config.model, seed, deal_index).map_err(policy)?;
    Ok(serde_json::to_value(report)?)
}
