use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact},
};
use rinnegan_game::{RawRules, ValidatedRules};
use rinnegan_store::{INTEGER_QUANTIZER, INTEGER_ROUNDING, RegretFormat};
use rinnegan_trainer::{RunIdentity, RunLimits, pruning::PruningConfig, variant::LearningVariant};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    limits::{BudgetLedger, HostLimits},
    manifest::{
        self, ArtifactIdentity, CodecSelection, ExportBlueprint, GameSpec, ResidentGeometry,
        RunSpec, SavePolicy, Schedule, StorageSpec, TrainingSpec,
    },
};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    HostLimit(String),
    #[error("{0}")]
    Io(#[source] std::io::Error),
    #[error("{0}")]
    Numeric(String),
}

impl ConfigError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Invalid(_) => 2,
            Self::HostLimit(_) => 3,
            Self::Io(_) => 4,
            Self::Numeric(_) => 5,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "CONFIG",
            Self::HostLimit(_) => "HOST_LIMIT",
            Self::Io(_) => "IO",
            Self::Numeric(_) => "NUMERIC",
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub(crate) fn io(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    schema: u32,
    run_id: String,
    seed: u64,
    profile: String,
    game: RawGame,
    abstraction: RawAbstraction,
    training: RawTraining,
    memory: RawMemory,
    storage: RawStorage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resident_geometry: Option<ResidentGeometry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawGame {
    players: u32,
    stack_chips: u64,
    small_blind: u64,
    big_blind: u64,
    ante: u64,
    rake: u64,
    rules: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawAbstraction {
    menu: String,
    buckets: [u32; 3],
    recall: String,
    artifact: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawTraining {
    algorithm: String,
    variant: String,
    regret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    units_per_chip: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rounding: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quantizer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    diagnostic_source: Option<String>,
    policy: String,
    pruning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prune_threshold_bits: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prune_warmup_epochs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prune_interval_epochs: Option<u64>,
    workers: u32,
    logical_chunk: u64,
    epoch_passes: u64,
    stop_after_passes: u64,
}

impl RawTraining {
    fn learning_variant(&self, profile: &str) -> Result<LearningVariant, ConfigError> {
        let has_prune_parameters = self.prune_threshold_bits.is_some()
            || self.prune_warmup_epochs.is_some()
            || self.prune_interval_epochs.is_some();
        let variant = match self.variant.as_str() {
            "R0" | "R1" if !self.pruning && !has_prune_parameters => LearningVariant::R1,
            "R2" if !self.pruning && !has_prune_parameters && self.regret == "f64" => {
                LearningVariant::R2
            }
            "R3" if self.pruning && self.regret == "f64" => {
                let threshold = self
                    .prune_threshold_bits
                    .as_deref()
                    .ok_or_else(|| ConfigError::invalid("R3 requires prune_threshold_bits"))?;
                if threshold.len() != 16
                    || !threshold
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(ConfigError::invalid(
                        "prune_threshold_bits requires 16 lowercase hex digits",
                    ));
                }
                let warmup_epochs = self.prune_warmup_epochs.unwrap_or(96);
                let forced_interval_epochs = self.prune_interval_epochs.unwrap_or(16);
                if profile != "micro" && (warmup_epochs != 96 || forced_interval_epochs != 16) {
                    return Err(ConfigError::invalid(
                        "local12 R3 requires 96 warmup epochs and 16-epoch forced blocks",
                    ));
                }
                LearningVariant::R3(PruningConfig {
                    threshold_bits: u64::from_str_radix(threshold, 16)
                        .map_err(|_| ConfigError::invalid("invalid pruning threshold bits"))?,
                    warmup_epochs,
                    forced_interval_epochs,
                })
            }
            _ => {
                return Err(ConfigError::invalid(
                    "unsupported learning variant or pruning parameters",
                ));
            }
        };
        if variant != LearningVariant::R1 {
            variant
                .validate(self.epoch_passes, self.regret_format()?)
                .map_err(|error| ConfigError::invalid(error.to_string()))?;
        }
        if variant != LearningVariant::R1 && (self.epoch_passes != 96 || self.logical_chunk != 6) {
            return Err(ConfigError::invalid(
                "R2 and R3 require 96-pass epochs and six-pass chunks",
            ));
        }
        if variant == LearningVariant::R2 && self.stop_after_passes / 96 > u64::from(u32::MAX) {
            return Err(ConfigError::invalid(
                "R2 epoch horizon exceeds timestamp capacity",
            ));
        }
        Ok(variant)
    }

    fn regret_format(&self) -> Result<RegretFormat, ConfigError> {
        let format = match (
            self.regret.as_str(),
            self.units_per_chip,
            self.rounding.as_deref(),
            self.quantizer.as_deref(),
        ) {
            ("f64", None, None, None) if self.variant == "R2" => RegretFormat::DiscountedF64,
            ("f64", None, None, None) => RegretFormat::F64,
            ("f32", None, None, None)
                if self.variant == "R1"
                    && matches!(self.epoch_passes, 96 | 384)
                    && self.logical_chunk == 6 =>
            {
                RegretFormat::F32
            }
            ("i32", Some(units_per_chip), Some(INTEGER_ROUNDING), Some(INTEGER_QUANTIZER))
                if self.variant == "R1"
                    && matches!(self.epoch_passes, 96 | 384)
                    && self.logical_chunk == 6 =>
            {
                RegretFormat::I32 { units_per_chip }
            }
            _ => {
                return Err(ConfigError::invalid(
                    "f64 and f32 forbid integer quantization fields; f32 and i32 require the 96- or 384-pass R1 schedule; i32 requires an explicit supported scale, ties-even rounding and epoch-sum-v1 quantizer",
                ));
            }
        };
        if let Some(source) = &self.diagnostic_source
            && (!matches!(format, RegretFormat::I32 { .. } | RegretFormat::F32)
                || source.len() != 64
                || !source
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        {
            return Err(ConfigError::invalid(
                "diagnostic_source requires i32 or f32 and a lowercase 64-digit hexadecimal source manifest digest",
            ));
        }
        format.validate().map_err(|error| match error {
            rinnegan_store::StoreError::Numeric(_) => ConfigError::Numeric(error.to_string()),
            _ => ConfigError::invalid(error.to_string()),
        })?;
        Ok(format)
    }
}

impl RawConfig {
    // All certified experiments share the immutable seed-17 card model.
    // The independently varied training seed controls deal and action streams.
    fn artifact_seed(&self) -> u64 {
        if self
            .resident_geometry
            .is_some_and(|geometry| geometry.certified)
        {
            17
        } else {
            self.seed
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum RawMemory {
    GiB(RawMemoryGib),
    MiB(RawMemoryMib),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawMemoryGib {
    environment_gib: u64,
    internal_gib: u64,
    payload_gib: u64,
    index_gib: u64,
    history_gib: u64,
    average_gib: u64,
    cards_gib: u64,
    workers_gib: u64,
    merge_gib: u64,
    other_gib: u64,
    max_load: f64,
    shards: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawMemoryMib {
    environment_mib: u64,
    internal_mib: u64,
    payload_mib: u64,
    index_mib: u64,
    history_mib: u64,
    average_mib: u64,
    cards_mib: u64,
    workers_mib: u64,
    merge_mib: u64,
    other_mib: u64,
    max_load: f64,
    shards: u32,
}

impl RawMemory {
    fn ledger(&self) -> Result<BudgetLedger, ConfigError> {
        match self {
            Self::GiB(m) => BudgetLedger::build(
                [
                    m.environment_gib,
                    m.internal_gib,
                    m.payload_gib,
                    m.index_gib,
                    m.history_gib,
                    m.average_gib,
                    m.cards_gib,
                    m.workers_gib,
                    m.merge_gib,
                    m.other_gib,
                ],
                1 << 30,
                m.max_load,
                m.shards,
            ),
            Self::MiB(m) => BudgetLedger::build(
                [
                    m.environment_mib,
                    m.internal_mib,
                    m.payload_mib,
                    m.index_mib,
                    m.history_mib,
                    m.average_mib,
                    m.cards_mib,
                    m.workers_mib,
                    m.merge_mib,
                    m.other_mib,
                ],
                1 << 20,
                m.max_load,
                m.shards,
            ),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawStorage {
    mode: String,
    run_root: String,
    keep_generations: u32,
    #[serde(default)]
    checkpoint_every_epochs: u64,
    min_free_gib: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    save_policy: Option<SavePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    save_interval_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint_codec: Option<CodecSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zstd_level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    export_blueprint: Option<ExportBlueprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observation_every_epochs: Option<u64>,
}

impl RawStorage {
    fn validate(&self, schema: u32) -> Result<(), ConfigError> {
        if schema == 1 {
            if self.save_policy.is_some()
                || self.save_interval_seconds.is_some()
                || self.checkpoint_codec.is_some()
                || self.zstd_level.is_some()
                || self.export_blueprint.is_some()
                || self.observation_every_epochs.is_some()
                || self.checkpoint_every_epochs == 0
            {
                return Err(ConfigError::invalid(
                    "schema 1 requires legacy storage settings",
                ));
            }
            return Ok(());
        }
        let policy = self.save_policy.unwrap_or(SavePolicy::Periodic);
        if !matches!(self.keep_generations, 1 | 2)
            || self.observation_every_epochs == Some(0)
            || (policy == SavePolicy::Periodic && self.checkpoint_every_epochs == 0)
            || (policy == SavePolicy::Interval) != self.save_interval_seconds.is_some()
            || self
                .save_interval_seconds
                .is_some_and(|seconds| seconds == 0)
            || match self
                .checkpoint_codec
                .unwrap_or(CodecSelection::Uncompressed)
            {
                CodecSelection::Uncompressed => self.zstd_level.is_some(),
                CodecSelection::Zstd => !matches!(self.zstd_level, Some(1 | 3)),
            }
            || (policy == SavePolicy::MemoryOnly && self.zstd_level.is_some())
        {
            return Err(ConfigError::invalid(
                "contradictory or invalid schema 2 storage settings",
            ));
        }
        Ok(())
    }
}

struct ValidatedConfig {
    raw: RawConfig,
    rules: ValidatedRules,
    menu: MenuId,
    ledger: BudgetLedger,
    schedule: Schedule,
    input_digest: String,
    directory: std::path::PathBuf,
}

/// Resolve a configuration against supplied ceilings without allocating its reservations.
pub fn resolve_config(path: &Path, host: &HostLimits) -> Result<RunSpec, ConfigError> {
    prepare(path)?.admit(host)
}

/// Resolve the exact measured-run identity from the verified card artifact.
/// This uses supplied ledger ceilings and makes no live host-admission claim.
pub fn release_identity_config(path: &Path) -> Result<RunSpec, ConfigError> {
    let host = HostLimits::new(40 << 30, 48 << 30);
    let config = prepare(path)?;
    config.ledger.admit(&host)?;
    let raw = &config.raw;
    let local12 = raw.profile == "local12";
    let card_budget_bytes = usize::try_from(config.ledger.reservations.cards_bytes)
        .map_err(|_| ConfigError::invalid("card reservation exceeds addressable size"))?;
    let artifact_spec = ArtifactSpec {
        seed: raw.artifact_seed(),
        buckets: raw.abstraction.buckets.map(|value| value as u16),
        training_count: if local12 { 10_000 } else { 128 },
        held_out_count: if local12 { 2_000 } else { 32 },
        card_budget_bytes,
    };
    let manifest = config.directory.join(&raw.abstraction.artifact);
    let model = VerifiedArtifact::load(&manifest, artifact_spec).map_err(|error| {
        ConfigError::invalid(format!("verified card artifact required: {error}"))
    })?;
    let artifact = ArtifactIdentity {
        path: raw.abstraction.artifact.clone(),
        status: "verified",
        digest: Some(blake3::Hash::from(model.identity()).to_hex().to_string()),
    };
    config.into_spec(&host, artifact)
}

/// Actual CLI preflight; reject malformed input before probing host capacity.
pub fn doctor_config(path: &Path) -> Result<RunSpec, ConfigError> {
    let config = prepare(path)?;
    if config
        .raw
        .resident_geometry
        .is_some_and(|geometry| geometry.certified)
    {
        let host = crate::monitor::HostMonitor::admit(&config.ledger)?;
        config.resolve_artifact(&host)
    } else {
        config.admit(&HostLimits::detect()?)
    }
}

/// Inputs to the card artifact lifecycle. Admission is independent of the
/// presence of the target manifest; a build can replace a corrupt manifest
/// only after its staged artifact has passed verification.
pub(crate) struct CardBuildConfig {
    pub profile: String,
    pub manifest_path: std::path::PathBuf,
    pub artifact_spec: rinnegan_abstraction::artifact::ArtifactSpec,
    pub host: HostLimits,
    pub full_profile_admitted: bool,
    pub full_profile_error: Option<String>,
}

pub(crate) fn card_config(
    path: &Path,
    output: Option<&Path>,
) -> Result<CardBuildConfig, ConfigError> {
    let config = prepare(path)?;
    card_stage_config(config, HostLimits::detect()?, output)
}

fn card_stage_config(
    config: ValidatedConfig,
    host: HostLimits,
    output: Option<&Path>,
) -> Result<CardBuildConfig, ConfigError> {
    // The offline cards stage reserves only the card budget. Admission of
    // the complete training profile remains a separate, stricter check.
    let full_profile_error = config
        .ledger
        .admit(&host)
        .err()
        .map(|error| error.to_string());
    let card_bytes = config.ledger.reservations.cards_bytes;
    if card_bytes > host.process_bytes || card_bytes > host.environment_bytes {
        return Err(ConfigError::HostLimit(format!(
            "card reservation {card_bytes} exceeds effective process/environment ceiling"
        )));
    }
    let (training_count, held_out_count) = match config.raw.profile.as_str() {
        "micro" => (128, 32),
        "local12" => (10_000, 2_000),
        _ => return Err(ConfigError::invalid("unsupported experiment profile")),
    };
    let card_budget_bytes = usize::try_from(config.ledger.reservations.cards_bytes)
        .map_err(|_| ConfigError::invalid("card reservation exceeds addressable size"))?;
    let buckets = config.raw.abstraction.buckets;
    let buckets = [
        u16::try_from(buckets[0]).map_err(|_| ConfigError::invalid("invalid flop bucket count"))?,
        u16::try_from(buckets[1]).map_err(|_| ConfigError::invalid("invalid turn bucket count"))?,
        u16::try_from(buckets[2])
            .map_err(|_| ConfigError::invalid("invalid river bucket count"))?,
    ];
    let artifact_seed = config.raw.artifact_seed();
    let manifest_path = output.map_or_else(
        || config.directory.join(config.raw.abstraction.artifact),
        Path::to_path_buf,
    );
    Ok(CardBuildConfig {
        profile: config.raw.profile,
        manifest_path,
        host,
        full_profile_admitted: full_profile_error.is_none(),
        full_profile_error,
        artifact_spec: rinnegan_abstraction::artifact::ArtifactSpec {
            seed: artifact_seed,
            buckets,
            training_count,
            held_out_count,
            card_budget_bytes,
        },
    })
}

/// Validate the profile for a bounded sizing experiment without admitting its
/// full training reservation.
pub(crate) fn sizing_config(
    path: &Path,
) -> Result<(String, ValidatedRules, [u32; 3], BudgetLedger), ConfigError> {
    let config = prepare(path)?;
    Ok((
        config.raw.profile,
        config.rules,
        config.raw.abstraction.buckets,
        config.ledger,
    ))
}

pub(crate) struct TrainingConfig {
    pub spec: RunSpec,
    pub rules: ValidatedRules,
    pub model: VerifiedArtifact,
    pub identity: RunIdentity,
    pub limits: RunLimits,
    pub run_root: PathBuf,
    pub manifest_path: PathBuf,
    pub rules_path: PathBuf,
    pub snapshot_toml: String,
}

/// Validate the entire run before creating a directory or installing state.
pub(crate) fn training_config(path: &Path) -> Result<TrainingConfig, ConfigError> {
    checked_training_config(path, false)
}

pub(crate) fn resident_training_config(path: &Path) -> Result<TrainingConfig, ConfigError> {
    checked_training_config(path, true)
}

impl TrainingConfig {
    pub(crate) fn is_r1(&self) -> bool {
        matches!(self.spec.training.variant.as_str(), "R1" | "R2" | "R3")
    }

    pub(crate) fn learning_variant(&self) -> LearningVariant {
        self.spec.training.learning_variant()
    }

    pub(crate) fn regret_format(&self) -> RegretFormat {
        self.spec.training.regret_format()
    }

    pub(crate) fn is_local12(&self) -> bool {
        self.spec.profile == "local12"
    }

    pub(crate) fn certified(&self) -> bool {
        self.spec
            .resident_geometry
            .is_some_and(|geometry| geometry.certified)
    }

    pub(crate) fn buckets(&self) -> [u16; 3] {
        self.spec.buckets.map(|value| value as u16)
    }
}

fn checked_training_config(path: &Path, allow_r1: bool) -> Result<TrainingConfig, ConfigError> {
    let config = prepare(path)?;
    let raw = &config.raw;
    let r0 = raw.training.variant == "R0"
        && raw.training.workers == 1
        && raw.training.epoch_passes == 1
        && raw.training.logical_chunk == 1;
    let r1 = allow_r1
        && matches!(raw.training.variant.as_str(), "R1" | "R2" | "R3")
        && raw.training.epoch_passes == 96
        && raw.training.logical_chunk == 6
        && raw.training.stop_after_passes == 288
        && (raw.schema == 2
            || raw.storage.checkpoint_every_epochs == 1 && raw.storage.keep_generations == 2)
        && config.ledger.shards == 4;
    let local12 = allow_r1
        && raw.profile == "local12"
        && raw.resident_geometry.is_some()
        && matches!(raw.training.variant.as_str(), "R1" | "R2" | "R3")
        && matches!(raw.training.epoch_passes, 96 | 384)
        && raw.training.logical_chunk == 6
        && raw.training.workers <= 32
        && (raw.schema == 2 || raw.storage.keep_generations == 2)
        && config.ledger.shards == 256;
    if !(local12 || raw.profile == "micro" && (r0 || r1)) {
        return Err(ConfigError::invalid(if allow_r1 {
            "resident training requires micro R0, micro R1 or an explicit local12 geometry"
        } else {
            "reference training requires micro R0, one worker and one pass per epoch"
        }));
    }
    let host = if raw
        .resident_geometry
        .is_some_and(|geometry| geometry.certified)
    {
        crate::monitor::HostMonitor::admit(&config.ledger)?
    } else {
        let host = HostLimits::detect()?;
        config.ledger.admit(&host)?;
        host
    };

    let reservations = &config.ledger.reservations;
    let bytes = |n: u64| {
        usize::try_from(n)
            .map_err(|_| ConfigError::invalid("reference reservation exceeds addressable size"))
    };
    // The reference map divides its budget equally between the three
    // categories. Use the smallest allowance for asymmetric configurations.
    let map_budget = reservations
        .payload_bytes
        .min(reservations.index_bytes)
        .min(reservations.history_bytes)
        .checked_mul(3)
        .ok_or_else(|| ConfigError::invalid("map reservation overflow"))?;
    let artifact_spec = ArtifactSpec {
        seed: raw.artifact_seed(),
        buckets: raw.abstraction.buckets.map(|value| value as u16),
        training_count: if local12 { 10_000 } else { 128 },
        held_out_count: if local12 { 2_000 } else { 32 },
        card_budget_bytes: bytes(reservations.cards_bytes)?,
    };
    let manifest_path = config.directory.join(&raw.abstraction.artifact);
    let model = VerifiedArtifact::load(&manifest_path, artifact_spec).map_err(|error| {
        ConfigError::invalid(format!("verified card artifact required: {error}"))
    })?;
    let cache_budget = artifact_spec
        .card_budget_bytes
        .checked_sub(model.model_bytes())
        .and_then(|n| n.checked_sub(model.scratch_bytes()))
        .ok_or_else(|| ConfigError::invalid("model and scratch exceed card reservation"))?;
    let mut limits = RunLimits::default();
    limits.map_bytes = limits.map_bytes.min(bytes(map_budget)?);
    limits.scratch_bytes = limits.scratch_bytes.min(bytes(reservations.workers_bytes)?);
    limits.cache_bytes = limits.cache_bytes.min(cache_budget);
    limits.max_slots = limits
        .max_slots
        .min(bytes(reservations.payload_bytes)? / raw.training.regret_format()?.stride());
    if let Some(geometry) = raw.resident_geometry {
        limits.max_slots = geometry.payload_slots;
        limits.max_rows = geometry
            .slots_per_shard
            .checked_mul(config.ledger.shards as usize)
            .ok_or_else(|| ConfigError::invalid("resident row capacity overflow"))?;
        limits.map_bytes = bytes(reservations.other_bytes)?;
        // Reserve cache space for the largest supported worker cohort, regardless
        // of the physical worker override used by a particular invocation.
        limits.cache_bytes =
            ((cache_budget / 32).saturating_sub(model.scratch_bytes())).min(limits.cache_bytes);
    }

    // Snapshot config paths point only into the run or its containing directory.
    // These display/storage paths do not alter the experiment fingerprint.
    let mut snapshot =
        toml::Value::try_from(raw).map_err(|e| ConfigError::invalid(e.to_string()))?;
    snapshot["abstraction"]["artifact"] = toml::Value::String("../cards/manifest.json".into());
    snapshot["storage"]["run_root"] = toml::Value::String("../..".into());
    let snapshot_toml =
        toml::to_string_pretty(&snapshot).map_err(|e| ConfigError::invalid(e.to_string()))?;
    let run_root = config.directory.join(&raw.storage.run_root);
    let rules_path = config.directory.join("rules/sixmax-v1.toml");
    let rules = config.rules.clone();
    let artifact = ArtifactIdentity {
        path: raw.abstraction.artifact.clone(),
        status: "verified",
        digest: Some(blake3::Hash::from(model.identity()).to_hex().to_string()),
    };
    let menu = *config.menu.digest().as_bytes();
    let spec = config.into_spec(&host, artifact)?;
    let experiment = blake3::Hash::from_hex(
        spec.learning_fingerprint
            .as_deref()
            .unwrap_or(&spec.experiment_fingerprint),
    )
    .map_err(|e| ConfigError::invalid(e.to_string()))?;
    let identity = RunIdentity {
        experiment: *experiment.as_bytes(),
        rules: *rules.fingerprint().as_bytes(),
        menu,
        artifact: model.identity(),
        seed: spec.seed,
        stop_after_passes: spec.training.stop_after_passes,
    };
    Ok(TrainingConfig {
        spec,
        rules,
        model,
        identity,
        limits,
        run_root,
        manifest_path,
        rules_path,
        snapshot_toml,
    })
}

pub(crate) fn read_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ConfigError> {
    let mut contents = Vec::new();
    let limit = u64::try_from(max_bytes)
        .ok()
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| ConfigError::invalid("file limit overflow"))?;
    fs::File::open(path)
        .map_err(ConfigError::io)?
        .take(limit)
        .read_to_end(&mut contents)
        .map_err(ConfigError::io)?;
    if contents.len() > max_bytes {
        return Err(ConfigError::invalid(format!(
            "file exceeds bounded fixture size: {}",
            path.display()
        )));
    }
    Ok(contents)
}

fn prepare(path: &Path) -> Result<ValidatedConfig, ConfigError> {
    let bytes = read_bounded(path, 256 * 1024)?;
    let input_digest = blake3::hash(&bytes).to_hex().to_string();
    let raw: RawConfig = parse_toml(&bytes)?;
    if !matches!(raw.schema, 1 | 2) {
        return Err(ConfigError::invalid("unsupported configuration schema"));
    }
    if raw.run_id.is_empty()
        || !raw
            .run_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(ConfigError::invalid(
            "run_id must contain ASCII letters, digits, hyphens or underscores",
        ));
    }
    if raw.game.players != 6 || raw.game.rules != "sixmax-v1" {
        return Err(ConfigError::invalid(
            "game requires six players and sixmax-v1 rules",
        ));
    }
    let directory = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let rules_path = directory.join("rules").join("sixmax-v1.toml");
    let rules: RawRules = parse_toml(&read_bounded(&rules_path, 256 * 1024)?)?;
    let rules = rules
        .validate()
        .map_err(|error| ConfigError::invalid(error.to_string()))?;
    if raw.game.rules != rules.id()
        || raw.game.stack_chips != rules.stack_chips()
        || raw.game.small_blind != rules.small_blind()
        || raw.game.big_blind != rules.big_blind()
        || raw.game.ante != rules.ante()
        || raw.game.rake != rules.rake()
    {
        return Err(ConfigError::invalid(
            "game settings are inconsistent with validated sixmax-v1 rules",
        ));
    }

    let expected_buckets = match raw.profile.as_str() {
        "micro" => [4; 3],
        "local12" => [12; 3],
        _ => return Err(ConfigError::invalid("unsupported experiment profile")),
    };
    let menu = MenuId::parse(&raw.abstraction.menu)
        .map_err(|error| ConfigError::invalid(error.to_string()))?;
    if raw.abstraction.buckets != expected_buckets
        || menu != MenuId::SmallV1
        || raw.abstraction.recall != "current-street"
        || raw.abstraction.artifact.trim().is_empty()
    {
        return Err(ConfigError::invalid(
            "unsupported or inconsistent abstraction profile, menu, buckets, recall or artifact",
        ));
    }

    let training = &raw.training;
    raw.storage.validate(raw.schema)?;
    if raw.schema == 2
        && (training.variant != "R1"
            || training.regret != "f64"
            || training.pruning
            || training.epoch_passes != 96
            || training.logical_chunk != 6)
    {
        return Err(ConfigError::invalid(
            "schema 2 requires unpruned f64 R1 with 96-pass epochs",
        ));
    }
    if training.algorithm != "external-sampling" || training.policy != "current-v1" {
        return Err(ConfigError::invalid(
            "unsupported reference training settings",
        ));
    }
    training.learning_variant(&raw.profile)?;
    let format = training.regret_format()?;
    if format != RegretFormat::F64
        && !((raw.profile == "micro" && training.epoch_passes == 96)
            || (raw.profile == "local12" && raw.resident_geometry.is_some()))
    {
        return Err(ConfigError::invalid(
            "typed resident formats require a micro 96-pass or explicit local12 geometry",
        ));
    }
    if training.workers == 0
        || training.logical_chunk == 0
        || training.epoch_passes == 0
        || training.stop_after_passes == 0
    {
        return Err(ConfigError::invalid("training counts must be positive"));
    }
    match training.variant.as_str() {
        "R0" if training.epoch_passes == 1 => {}
        "R1" | "R2" | "R3"
            if training.epoch_passes.is_multiple_of(6)
                && training.logical_chunk.is_multiple_of(6) => {}
        _ => {
            return Err(ConfigError::invalid(
                "R0 requires one pass per epoch; R1 requires full six-seat epoch cycles",
            ));
        }
    }
    if !training.epoch_passes.is_multiple_of(training.logical_chunk)
        || !training
            .stop_after_passes
            .is_multiple_of(training.epoch_passes)
    {
        return Err(ConfigError::invalid(
            "training schedule must be exactly divisible",
        ));
    }
    if raw.storage.mode != "resident"
        || raw.storage.run_root.trim().is_empty()
        || raw.storage.keep_generations == 0
        || raw.storage.min_free_gib == 0
    {
        return Err(ConfigError::invalid("invalid resident storage settings"));
    }
    raw.storage
        .min_free_gib
        .checked_mul(1 << 30)
        .ok_or_else(|| ConfigError::invalid("storage minimum free space overflows bytes"))?;
    let epochs = training.stop_after_passes / training.epoch_passes;
    let schedule = Schedule {
        epochs,
        passes_per_seat: training.stop_after_passes / 6,
        passes_by_seat: std::array::from_fn(|seat| {
            training.stop_after_passes / 6
                + u64::from((seat as u64) < training.stop_after_passes % 6)
        }),
        scheduled_checkpoints: match raw.storage.save_policy.unwrap_or(SavePolicy::Periodic) {
            SavePolicy::Periodic => epochs / raw.storage.checkpoint_every_epochs,
            SavePolicy::OnExit => 1,
            SavePolicy::Interval | SavePolicy::MemoryOnly => 0,
        },
    };
    let ledger = raw.memory.ledger()?;
    if let Some(geometry) = raw.resident_geometry {
        if raw.profile != "local12"
            || !matches!(raw.training.variant.as_str(), "R1" | "R2" | "R3")
            || !matches!(raw.training.epoch_passes, 96 | 384)
            || raw.training.logical_chunk != 6
            || ledger.shards != 256
            || ledger.max_load != 0.8
            || raw.training.workers > 32
            || [
                geometry.payload_slots,
                geometry.slots_per_shard,
                geometry.prefix_nodes,
                geometry.prefix_slots,
            ]
            .contains(&0)
            || geometry.prefix_slots < geometry.prefix_nodes
        {
            return Err(ConfigError::invalid(
                "invalid local12 resident geometry or schedule",
            ));
        }
        let gib = 1u64 << 30;
        if geometry.certified
            && (ledger.environment_bytes != 48 * gib
                || ledger.internal_bytes != 40 * gib
                || ledger.reservations.as_array() != [16, 10, 4, 2, 2, 2, 2, 2].map(|n| n * gib)
                || raw.storage.min_free_gib < 50
                || !matches!(raw.seed, 17 | 29 | 43 | 71))
        {
            return Err(ConfigError::invalid(
                "certified local12 requires a frozen training seed (17, 29, 43 or 71), the 40/48 GiB ledger and 50 GiB disk floor",
            ));
        }
    }
    Ok(ValidatedConfig {
        raw,
        rules,
        menu,
        ledger,
        schedule,
        input_digest,
        directory,
    })
}

fn parse_toml<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, ConfigError> {
    let text =
        std::str::from_utf8(bytes).map_err(|error| ConfigError::invalid(error.to_string()))?;
    toml::from_str(text).map_err(|error| ConfigError::invalid(error.to_string()))
}

impl ValidatedConfig {
    fn admit(self, host: &HostLimits) -> Result<RunSpec, ConfigError> {
        self.ledger.admit(host)?;
        self.resolve_artifact(host)
    }

    fn resolve_artifact(self, host: &HostLimits) -> Result<RunSpec, ConfigError> {
        let artifact = match fs::read(self.directory.join(&self.raw.abstraction.artifact)) {
            Ok(bytes) => ArtifactIdentity {
                path: self.raw.abstraction.artifact.clone(),
                status: "present-unverified",
                digest: Some(blake3::hash(&bytes).to_hex().to_string()),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => ArtifactIdentity {
                path: self.raw.abstraction.artifact.clone(),
                status: "pending",
                digest: None,
            },
            Err(error) => return Err(ConfigError::io(error)),
        };
        self.into_spec(host, artifact)
    }

    fn into_spec(
        self,
        host: &HostLimits,
        artifact: ArtifactIdentity,
    ) -> Result<RunSpec, ConfigError> {
        let raw = self.raw;
        let mut spec =
            RunSpec {
                status: "ok",
                schema: raw.schema,
                run_id: raw.run_id,
                profile: raw.profile,
                seed: raw.seed,
                input_digest: self.input_digest,
                experiment_fingerprint: String::new(),
                learning_fingerprint: None,
                fingerprint_schema: if matches!(raw.training.variant.as_str(), "R2" | "R3") {
                    7
                } else if raw.training.regret == "f32" {
                    6
                } else if raw.training.regret == "i32" {
                    5
                } else if raw.resident_geometry.is_some() {
                    4
                } else {
                    manifest::FINGERPRINT_SCHEMA
                },
                chance: rinnegan_cards::CHANCE_IDENTITY,
                rules_fingerprint: self.rules.fingerprint().to_string(),
                game: GameSpec {
                    rules: raw.game.rules,
                    seats: self.rules.seats(),
                    players: raw.game.players,
                    stack_chips: raw.game.stack_chips,
                    small_blind: raw.game.small_blind,
                    big_blind: raw.game.big_blind,
                    ante: raw.game.ante,
                    rake: raw.game.rake,
                },
                menu: raw.abstraction.menu,
                menu_digest: self.menu.digest().to_string(),
                buckets: raw.abstraction.buckets,
                recall: raw.abstraction.recall,
                artifact,
                training: TrainingSpec {
                    algorithm: raw.training.algorithm,
                    update_contract: match (
                        raw.training.variant.as_str(),
                        raw.training.regret.as_str(),
                    ) {
                        ("R2", _) => Some(rinnegan_trainer::variant::R2_CONTRACT),
                        ("R3", _) => Some(rinnegan_trainer::variant::R3_CONTRACT),
                        (_, "f32") => Some(rinnegan_store::F32_UPDATE_CONTRACT),
                        _ => None,
                    },
                    variant: raw.training.variant,
                    regret: raw.training.regret,
                    units_per_chip: raw.training.units_per_chip,
                    rounding: raw.training.rounding,
                    quantizer: raw.training.quantizer,
                    diagnostic_source: raw.training.diagnostic_source,
                    policy: raw.training.policy,
                    pruning: raw.training.pruning,
                    prune_threshold_bits: raw.training.prune_threshold_bits,
                    prune_warmup_epochs: raw.training.prune_warmup_epochs,
                    prune_interval_epochs: raw.training.prune_interval_epochs,
                    workers: raw.training.workers,
                    logical_chunk: raw.training.logical_chunk,
                    epoch_passes: raw.training.epoch_passes,
                    stop_after_passes: raw.training.stop_after_passes,
                },
                ledger: self.ledger,
                schedule: self.schedule,
                host: host.clone(),
                resident_geometry: raw.resident_geometry,
                storage: StorageSpec {
                    mode: raw.storage.mode,
                    run_root: raw.storage.run_root,
                    keep_generations: raw.storage.keep_generations,
                    checkpoint_every_epochs: raw.storage.checkpoint_every_epochs,
                    save_policy: raw.storage.save_policy,
                    save_interval_seconds: raw.storage.save_interval_seconds,
                    checkpoint_codec: raw.storage.checkpoint_codec,
                    zstd_level: raw.storage.zstd_level,
                    export_blueprint: raw.storage.export_blueprint,
                    observation_every_epochs: raw.storage.observation_every_epochs,
                    min_free_bytes: raw.storage.min_free_gib.checked_mul(1 << 30).ok_or_else(
                        || ConfigError::invalid("storage minimum free space overflows bytes"),
                    )?,
                },
            };
        spec.experiment_fingerprint = manifest::fingerprint(&spec);
        spec.learning_fingerprint = manifest::learning_fingerprint(&spec);
        Ok(spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local12_layout_and_execution_identity_are_separate_from_learning() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs");
        let host = HostLimits::new(40 << 30, 48 << 30);
        let spec = |config: ValidatedConfig| {
            config
                .into_spec(
                    &host,
                    ArtifactIdentity {
                        path: "fixture".into(),
                        status: "verified",
                        digest: Some("card-model".into()),
                    },
                )
                .unwrap()
        };
        let original = spec(prepare(&fixtures.join("local12-pilot.toml")).unwrap());
        for layout in [
            rinnegan_store::ActionLayoutKind::Wide,
            rinnegan_store::ActionLayoutKind::Occupied,
        ] {
            let mut config = prepare(&fixtures.join("local12-pilot.toml")).unwrap();
            let geometry = config.raw.resident_geometry.as_mut().unwrap();
            geometry.action_layout = layout;
            geometry.payload_slots /= 2;
            config.raw.training.workers = 8;
            config.raw.storage.checkpoint_every_epochs = 500;
            let changed = spec(config);
            assert_eq!(changed.learning_fingerprint, original.learning_fingerprint);
            assert_ne!(
                changed.experiment_fingerprint,
                original.experiment_fingerprint
            );
        }
        let mut schedule = prepare(&fixtures.join("local12-benchmark.toml")).unwrap();
        schedule.raw.training.stop_after_passes = 10_000_128;
        let changed = spec(schedule);
        let mut same_horizon = prepare(&fixtures.join("local12-pilot.toml")).unwrap();
        same_horizon.raw.training.stop_after_passes = 10_000_128;
        assert!(original.learning_fingerprint.is_some());
        assert_ne!(
            changed.learning_fingerprint,
            spec(same_horizon).learning_fingerprint
        );
        let legacy = prepare(&fixtures.join("local12.toml"))
            .unwrap()
            .into_spec(
                &host,
                ArtifactIdentity {
                    path: "fixture".into(),
                    status: "pending",
                    digest: None,
                },
            )
            .unwrap();
        assert_eq!(legacy.fingerprint_schema, 3);
        assert_eq!(
            legacy.experiment_fingerprint,
            "cca3bd4531ece0cd1c584781920222c3db1bd831adbcbf034a7346384b9b1ce0"
        );
        assert!(legacy.learning_fingerprint.is_none());
    }

    #[test]
    fn learning_variant_contracts_are_distinct_and_validate_parameters() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/local12-pilot.toml");
        let host = HostLimits::new(40 << 30, 48 << 30);
        let fingerprint = |config: ValidatedConfig| {
            config
                .into_spec(
                    &host,
                    ArtifactIdentity {
                        path: "fixture".into(),
                        status: "verified",
                        digest: Some("card-model".into()),
                    },
                )
                .unwrap()
                .learning_fingerprint
                .unwrap()
        };
        let r1 = fingerprint(prepare(&path).unwrap());
        let mut r2 = prepare(&path).unwrap();
        r2.raw.training.variant = "R2".into();
        assert_eq!(
            r2.raw.training.learning_variant("local12").unwrap(),
            LearningVariant::R2
        );
        assert_eq!(
            r2.raw.training.regret_format().unwrap(),
            RegretFormat::DiscountedF64
        );
        r2.raw.training.pruning = true;
        assert!(r2.raw.training.learning_variant("local12").is_err());
        r2.raw.training.pruning = false;
        assert_ne!(fingerprint(r2), r1);

        let mut r3 = prepare(&path).unwrap();
        r3.raw.training.variant = "R3".into();
        r3.raw.training.pruning = true;
        assert!(r3.raw.training.learning_variant("local12").is_err());
        r3.raw.training.prune_threshold_bits = Some(format!("{:016x}", 1.0f64.to_bits()));
        assert!(r3.raw.training.learning_variant("local12").is_err());
        r3.raw.training.prune_threshold_bits = Some(format!("{:016x}", (-1.0f64).to_bits()));
        r3.raw.training.prune_warmup_epochs = Some(1);
        assert!(r3.raw.training.learning_variant("local12").is_err());
        assert!(r3.raw.training.learning_variant("micro").is_ok());
        r3.raw.training.prune_warmup_epochs = None;
        let first = fingerprint(r3);
        assert_ne!(first, r1);

        let mut changed = prepare(&path).unwrap();
        changed.raw.training.variant = "R3".into();
        changed.raw.training.pruning = true;
        changed.raw.training.prune_threshold_bits = Some(format!("{:016x}", (-2.0f64).to_bits()));
        assert_ne!(fingerprint(changed), first);
    }

    #[test]
    fn integer_training_contract_and_identity() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/local12-pilot.toml");
        let host = HostLimits::new(40 << 30, 48 << 30);
        let spec = |config: ValidatedConfig| {
            config
                .into_spec(
                    &host,
                    ArtifactIdentity {
                        path: "fixture".into(),
                        status: "verified",
                        digest: Some("card-model".into()),
                    },
                )
                .unwrap()
        };
        let original = spec(prepare(&path).unwrap());
        let serialized = serde_json::to_value(&original.training).unwrap();
        assert!(serialized.get("units_per_chip").is_none());
        assert!(serialized.get("rounding").is_none());
        assert!(serialized.get("quantizer").is_none());

        let mut previous = original.learning_fingerprint;
        for scale in [1, 4, 16, 64, 256] {
            let mut config = prepare(&path).unwrap();
            let training = &mut config.raw.training;
            training.regret = "i32".into();
            assert!(training.regret_format().is_err());
            training.units_per_chip = Some(scale);
            training.rounding = Some(INTEGER_ROUNDING.into());
            training.quantizer = Some(INTEGER_QUANTIZER.into());
            assert_eq!(
                training.regret_format().unwrap(),
                RegretFormat::I32 {
                    units_per_chip: scale
                }
            );
            training.variant = "R0".into();
            assert!(training.regret_format().is_err());
            training.variant = "R1".into();
            training.units_per_chip = Some(0);
            assert!(training.regret_format().is_err());
            training.units_per_chip = Some(scale);
            training.regret = "f64".into();
            assert!(training.regret_format().is_err());
            training.regret = "i32".into();

            let spec = spec(config);
            assert_eq!(spec.fingerprint_schema, 5);
            assert!(spec.learning_fingerprint.is_some());
            assert_ne!(spec.learning_fingerprint, previous);
            previous = spec.learning_fingerprint;
        }
    }

    #[test]
    fn offline_card_stage_preserves_full_profile_admission() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/local12.toml");
        let gib = 1_u64 << 30;
        let host = HostLimits::new(40 * gib, 40 * gib);
        let stage = card_stage_config(prepare(&path).unwrap(), host.clone(), None).unwrap();
        assert_eq!(stage.artifact_spec.card_budget_bytes, 2 << 30);
        assert_eq!(stage.artifact_spec.buckets, [12; 3]);
        assert_eq!(stage.artifact_spec.training_count, 10_000);
        assert_eq!(stage.artifact_spec.held_out_count, 2_000);
        assert!(!stage.full_profile_admitted);
        assert!(
            stage
                .full_profile_error
                .unwrap()
                .contains("environment budget")
        );
        assert!(matches!(
            resolve_config(&path, &host),
            Err(ConfigError::HostLimit(_))
        ));

        let constrained = HostLimits::new(gib, gib);
        assert!(matches!(
            card_stage_config(prepare(&path).unwrap(), constrained, None),
            Err(ConfigError::HostLimit(_))
        ));
        let qualified = HostLimits::new(40 * gib, 48 * gib);
        let stage = card_stage_config(prepare(&path).unwrap(), qualified.clone(), None).unwrap();
        assert!(stage.full_profile_admitted);
        assert!(stage.full_profile_error.is_none());
        assert!(resolve_config(&path, &qualified).is_ok());
    }
}
