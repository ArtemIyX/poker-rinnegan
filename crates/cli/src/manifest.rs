use rinnegan_cards::ChanceIdentity;
use rinnegan_store::{
    ActionLayoutKind, INTEGER_QUANTIZER, INTEGER_REDUCTION, INTEGER_ROUNDING, RegretFormat,
};
use rinnegan_trainer::{pruning::PruningConfig, variant::LearningVariant};
use serde::{Deserialize, Serialize};

use crate::limits::{BudgetLedger, HostLimits};

pub(crate) const FINGERPRINT_SCHEMA: u32 = 3;

/// The validated configuration, with identity independent of host and output paths.
#[derive(Debug, Serialize)]
pub struct RunSpec {
    pub(crate) status: &'static str,
    pub(crate) schema: u32,
    pub(crate) run_id: String,
    pub(crate) profile: String,
    pub(crate) seed: u64,
    pub(crate) input_digest: String,
    pub(crate) experiment_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) learning_fingerprint: Option<String>,
    pub(crate) fingerprint_schema: u32,
    pub(crate) chance: ChanceIdentity,
    pub(crate) rules_fingerprint: String,
    pub(crate) game: GameSpec,
    pub(crate) menu: String,
    pub(crate) menu_digest: String,
    pub(crate) buckets: [u32; 3],
    pub(crate) recall: String,
    pub(crate) artifact: ArtifactIdentity,
    pub(crate) training: TrainingSpec,
    pub(crate) ledger: BudgetLedger,
    pub(crate) schedule: Schedule,
    pub(crate) host: HostLimits,
    pub(crate) storage: StorageSpec,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resident_geometry: Option<ResidentGeometry>,
}

impl RunSpec {
    pub fn experiment_fingerprint(&self) -> &str {
        &self.experiment_fingerprint
    }
    pub fn menu_digest(&self) -> &str {
        &self.menu_digest
    }
    pub fn chance_identity(&self) -> ChanceIdentity {
        self.chance
    }
    pub fn input_digest(&self) -> &str {
        &self.input_digest
    }
    pub fn ledger(&self) -> &BudgetLedger {
        &self.ledger
    }
    pub fn schedule(&self) -> &Schedule {
        &self.schedule
    }
    pub fn canonical_bytes(&self) -> Vec<u8> {
        canonical_bytes(self)
    }
}

#[derive(Debug, Serialize)]
pub struct GameSpec {
    pub(crate) rules: String,
    pub(crate) seats: [rinnegan_game::Seat; 6],
    pub(crate) players: u32,
    pub(crate) stack_chips: u64,
    pub(crate) small_blind: u64,
    pub(crate) big_blind: u64,
    pub(crate) ante: u64,
    pub(crate) rake: u64,
}

#[derive(Debug, Serialize)]
pub struct ArtifactIdentity {
    pub(crate) path: String,
    pub(crate) status: &'static str,
    pub(crate) digest: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TrainingSpec {
    pub(crate) algorithm: String,
    pub(crate) variant: String,
    pub(crate) regret: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) update_contract: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) units_per_chip: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rounding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) quantizer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) diagnostic_source: Option<String>,
    pub(crate) policy: String,
    pub(crate) pruning: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prune_threshold_bits: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prune_warmup_epochs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prune_interval_epochs: Option<u64>,
    pub(crate) workers: u32,
    pub(crate) logical_chunk: u64,
    pub(crate) epoch_passes: u64,
    pub(crate) stop_after_passes: u64,
}

impl TrainingSpec {
    pub fn learning_variant(&self) -> LearningVariant {
        match self.variant.as_str() {
            "R2" => LearningVariant::R2,
            "R3" => LearningVariant::R3(PruningConfig {
                threshold_bits: u64::from_str_radix(
                    self.prune_threshold_bits
                        .as_deref()
                        .expect("validated threshold"),
                    16,
                )
                .expect("validated bits"),
                warmup_epochs: self.prune_warmup_epochs.unwrap_or(96),
                forced_interval_epochs: self.prune_interval_epochs.unwrap_or(16),
            }),
            _ => LearningVariant::R1,
        }
    }

    /// This type is constructed only by validated configuration resolution.
    pub fn regret_format(&self) -> RegretFormat {
        match (self.regret.as_str(), self.units_per_chip) {
            ("f32", None) => RegretFormat::F32,
            ("i32", Some(units_per_chip)) => RegretFormat::I32 { units_per_chip },
            ("f64", None) if self.variant == "R2" => RegretFormat::DiscountedF64,
            ("f64", None) => RegretFormat::F64,
            _ => unreachable!("validated regret format"),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Schedule {
    pub epochs: u64,
    pub passes_per_seat: u64,
    pub passes_by_seat: [u64; 6],
    pub scheduled_checkpoints: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResidentGeometry {
    pub payload_slots: usize,
    pub slots_per_shard: usize,
    pub prefix_nodes: usize,
    pub prefix_slots: usize,
    pub action_layout: ActionLayoutKind,
    pub certified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SavePolicy {
    Periodic,
    Interval,
    OnExit,
    MemoryOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExportBlueprint {
    None,
    OnSuccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodecSelection {
    Uncompressed,
    Zstd,
}

#[derive(Debug, Serialize)]
pub struct StorageSpec {
    pub(crate) mode: String,
    pub(crate) run_root: String,
    pub(crate) keep_generations: u32,
    pub(crate) checkpoint_every_epochs: u64,
    pub(crate) min_free_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) save_policy: Option<SavePolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) save_interval_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) checkpoint_codec: Option<CodecSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) zstd_level: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) export_blueprint: Option<ExportBlueprint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) observation_every_epochs: Option<u64>,
}

impl StorageSpec {
    pub(crate) fn policy(&self) -> SavePolicy {
        self.save_policy.unwrap_or(SavePolicy::Periodic)
    }

    pub(crate) fn codec(&self) -> rinnegan_store::codec::CheckpointCodec {
        use rinnegan_store::codec::CheckpointCodec;
        match self.zstd_level {
            Some(1) => CheckpointCodec::Zstd1,
            Some(3) => CheckpointCodec::Zstd3,
            _ => CheckpointCodec::Uncompressed,
        }
    }

    pub(crate) fn exports_blueprint(&self) -> bool {
        self.export_blueprint == Some(ExportBlueprint::OnSuccess)
    }
}

/// Schema 3 retains the schema-2 field order and appends the lowercase menu
/// digest. Schema 2 introduced the six chance identifiers.
/// Numeric fields are little-endian and strings are length-prefixed UTF-8.
/// Paths, probe results and display/run IDs are intentionally excluded.
pub(crate) fn fingerprint(spec: &RunSpec) -> String {
    blake3::hash(&canonical_bytes(spec)).to_hex().to_string()
}

pub(crate) fn learning_fingerprint(spec: &RunSpec) -> Option<String> {
    let supported = (spec.profile == "micro" && spec.training.epoch_passes == 96)
        || (spec.profile == "local12"
            && spec.resident_geometry.is_some()
            && matches!(spec.training.epoch_passes, 96 | 384));
    (supported
        && matches!(spec.training.variant.as_str(), "R1" | "R2" | "R3")
        && spec.training.logical_chunk == 6)
        .then(|| {
            blake3::hash(&identity_bytes(spec, true))
                .to_hex()
                .to_string()
        })
}

fn canonical_bytes(spec: &RunSpec) -> Vec<u8> {
    identity_bytes(spec, false)
}

fn identity_bytes(spec: &RunSpec, learning: bool) -> Vec<u8> {
    let mut hash = Vec::new();
    let format = spec.training.regret_format();
    if learning {
        match format {
            RegretFormat::F64 if spec.training.variant == "R3" => {
                hash.extend_from_slice(b"rinnegan-learning-r3\0")
            }
            RegretFormat::DiscountedF64 => hash.extend_from_slice(b"rinnegan-learning-r2\0"),
            RegretFormat::F64 => hash.extend_from_slice(b"rinnegan-learning-r1\0"),
            RegretFormat::I32 { .. } => hash.extend_from_slice(b"rinnegan-learning-r1-i32\0"),
            RegretFormat::F32 => hash.extend_from_slice(b"rinnegan-learning-r1-f32\0"),
        }
        hash.extend_from_slice(&1u32.to_le_bytes());
        string(
            &mut hash,
            &rinnegan_trainer::variant::contract_for_variant(
                spec.training.epoch_passes,
                format,
                spec.training.learning_variant(),
            )
            .expect("validated epoch schedule"),
        );
    } else {
        hash.extend_from_slice(b"rinnegan-experiment\0");
        hash.extend_from_slice(&spec.fingerprint_schema.to_le_bytes());
    }
    fn string(hash: &mut Vec<u8>, value: &str) {
        hash.extend_from_slice(&(value.len() as u64).to_le_bytes());
        hash.extend_from_slice(value.as_bytes());
    }
    string(&mut hash, &spec.rules_fingerprint);
    string(&mut hash, &spec.profile);
    hash.extend_from_slice(&spec.seed.to_le_bytes());
    string(&mut hash, &spec.menu);
    for bucket in spec.buckets {
        hash.extend_from_slice(&bucket.to_le_bytes());
    }
    string(&mut hash, &spec.recall);
    match &spec.artifact.digest {
        Some(digest) => {
            hash.extend_from_slice(&[1]);
            string(&mut hash, digest);
        }
        None => {
            hash.extend_from_slice(&[0]);
        }
    }
    let training = &spec.training;
    for value in [
        &training.algorithm,
        &training.variant,
        &training.regret,
        &training.policy,
    ] {
        string(&mut hash, value);
    }
    if let RegretFormat::I32 { units_per_chip } = format {
        hash.extend_from_slice(&units_per_chip.to_le_bytes());
        string(&mut hash, INTEGER_ROUNDING);
        string(&mut hash, INTEGER_QUANTIZER);
        string(&mut hash, INTEGER_REDUCTION);
        string(&mut hash, "i32-le");
        hash.extend_from_slice(&(format.stride() as u32).to_le_bytes());
    }
    if format == RegretFormat::F32 {
        string(&mut hash, rinnegan_store::F32_UPDATE_CONTRACT);
        string(&mut hash, "nearest-ties-even");
        string(&mut hash, INTEGER_REDUCTION);
        string(&mut hash, "f32-le");
        hash.extend_from_slice(&(format.stride() as u32).to_le_bytes());
    }
    hash.extend_from_slice(&[u8::from(training.pruning)]);
    if !learning && training.learning_variant() != LearningVariant::R1 {
        string(
            &mut hash,
            &rinnegan_trainer::variant::contract_for_variant(
                training.epoch_passes,
                format,
                training.learning_variant(),
            )
            .expect("validated epoch schedule"),
        );
    }
    if let LearningVariant::R3(parameters) = training.learning_variant() {
        hash.extend_from_slice(&parameters.threshold_bits.to_le_bytes());
        hash.extend_from_slice(&parameters.warmup_epochs.to_le_bytes());
        hash.extend_from_slice(&parameters.forced_interval_epochs.to_le_bytes());
    }
    if !learning {
        hash.extend_from_slice(&u64::from(training.workers).to_le_bytes());
    }
    for value in [
        training.logical_chunk,
        training.epoch_passes,
        training.stop_after_passes,
    ] {
        hash.extend_from_slice(&value.to_le_bytes());
    }
    if !learning {
        let ledger = &spec.ledger;
        for bytes in [ledger.internal_bytes, ledger.environment_bytes]
            .into_iter()
            .chain(ledger.reservations.as_array())
        {
            hash.extend_from_slice(&bytes.to_le_bytes());
        }
        hash.extend_from_slice(&ledger.max_load.to_bits().to_le_bytes());
        hash.extend_from_slice(&ledger.shards.to_le_bytes());
        string(&mut hash, &spec.storage.mode);
        hash.extend_from_slice(&spec.storage.keep_generations.to_le_bytes());
        hash.extend_from_slice(&spec.storage.checkpoint_every_epochs.to_le_bytes());
        hash.extend_from_slice(&spec.storage.min_free_bytes.to_le_bytes());
        if let Some(geometry) = spec.resident_geometry {
            string(&mut hash, "resident-geometry-v1");
            for value in [
                geometry.payload_slots,
                geometry.slots_per_shard,
                geometry.prefix_nodes,
                geometry.prefix_slots,
            ] {
                hash.extend_from_slice(&(value as u64).to_le_bytes());
            }
            hash.push(match geometry.action_layout {
                ActionLayoutKind::Wide => 0,
                ActionLayoutKind::Compact => 1,
                ActionLayoutKind::Occupied => 2,
            });
            hash.push(u8::from(geometry.certified));
        }
    }
    if !learning && spec.schema == 2 {
        string(&mut hash, "resident-persistence-v2");
        let storage = &spec.storage;
        hash.push(match storage.policy() {
            SavePolicy::Periodic => 0,
            SavePolicy::Interval => 1,
            SavePolicy::OnExit => 2,
            SavePolicy::MemoryOnly => 3,
        });
        hash.extend_from_slice(&storage.save_interval_seconds.unwrap_or(0).to_le_bytes());
        hash.push(storage.zstd_level.unwrap_or(0));
        hash.push(u8::from(storage.exports_blueprint()));
        hash.extend_from_slice(&storage.observation_every_epochs.unwrap_or(0).to_le_bytes());
    }
    let chance = spec.chance;
    for value in [
        chance.generator,
        chance.seed_derivation,
        chance.card_encoding,
        chance.shuffle,
        chance.bounded_sampler,
        chance.deal_order,
    ] {
        string(&mut hash, value);
    }
    string(&mut hash, &spec.menu_digest);
    if let Some(source) = &training.diagnostic_source {
        string(&mut hash, "diagnostic-source-v1");
        string(&mut hash, source);
    }
    hash
}
