use std::{fs, path::Path};

use rinnegan_abstraction::MenuId;
use rinnegan_game::{RawRules, ValidatedRules};
use serde::Deserialize;
use thiserror::Error;

use crate::{
    limits::{BudgetLedger, HostLimits},
    manifest::{self, ArtifactIdentity, GameSpec, RunSpec, Schedule, StorageSpec, TrainingSpec},
};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    HostLimit(String),
    #[error("{0}")]
    Io(#[source] std::io::Error),
}

impl ConfigError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Invalid(_) => 2,
            Self::HostLimit(_) => 3,
            Self::Io(_) => 4,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "CONFIG",
            Self::HostLimit(_) => "HOST_LIMIT",
            Self::Io(_) => "IO",
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub(crate) fn io(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Deserialize)]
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
}

#[derive(Deserialize)]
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAbstraction {
    menu: String,
    buckets: [u32; 3],
    recall: String,
    artifact: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTraining {
    algorithm: String,
    variant: String,
    regret: String,
    policy: String,
    pruning: bool,
    workers: u32,
    logical_chunk: u64,
    epoch_passes: u64,
    stop_after_passes: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawMemory {
    GiB(RawMemoryGib),
    MiB(RawMemoryMib),
}

#[derive(Deserialize)]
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

#[derive(Deserialize)]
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStorage {
    mode: String,
    run_root: String,
    keep_generations: u32,
    checkpoint_every_epochs: u64,
    min_free_gib: u64,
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

/// Actual CLI preflight; reject malformed input before probing host capacity.
pub fn doctor_config(path: &Path) -> Result<RunSpec, ConfigError> {
    let config = prepare(path)?;
    config.admit(&HostLimits::detect()?)
}

fn prepare(path: &Path) -> Result<ValidatedConfig, ConfigError> {
    let bytes = fs::read(path).map_err(ConfigError::io)?;
    let input_digest = blake3::hash(&bytes).to_hex().to_string();
    let raw: RawConfig = parse_toml(&bytes)?;
    if raw.schema != 1 {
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
    let rules: RawRules = parse_toml(&fs::read(rules_path).map_err(ConfigError::io)?)?;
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
    if training.algorithm != "external-sampling"
        || training.regret != "f64"
        || training.policy != "current-v1"
        || training.pruning
    {
        return Err(ConfigError::invalid(
            "unsupported reference training settings",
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
        "R1" if training.epoch_passes.is_multiple_of(6)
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
        || raw.storage.checkpoint_every_epochs == 0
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
        scheduled_checkpoints: epochs / raw.storage.checkpoint_every_epochs,
    };
    let ledger = raw.memory.ledger()?;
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
        let raw = self.raw;
        let artifact = match fs::read(self.directory.join(&raw.abstraction.artifact)) {
            Ok(bytes) => ArtifactIdentity {
                path: raw.abstraction.artifact,
                status: "present-unverified",
                digest: Some(blake3::hash(&bytes).to_hex().to_string()),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => ArtifactIdentity {
                path: raw.abstraction.artifact,
                status: "pending",
                digest: None,
            },
            Err(error) => return Err(ConfigError::io(error)),
        };
        let mut spec =
            RunSpec {
                status: "ok",
                schema: raw.schema,
                run_id: raw.run_id,
                profile: raw.profile,
                seed: raw.seed,
                input_digest: self.input_digest,
                experiment_fingerprint: String::new(),
                fingerprint_schema: manifest::FINGERPRINT_SCHEMA,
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
                    variant: raw.training.variant,
                    regret: raw.training.regret,
                    policy: raw.training.policy,
                    pruning: raw.training.pruning,
                    workers: raw.training.workers,
                    logical_chunk: raw.training.logical_chunk,
                    epoch_passes: raw.training.epoch_passes,
                    stop_after_passes: raw.training.stop_after_passes,
                },
                ledger: self.ledger,
                schedule: self.schedule,
                host: host.clone(),
                storage: StorageSpec {
                    mode: raw.storage.mode,
                    run_root: raw.storage.run_root,
                    keep_generations: raw.storage.keep_generations,
                    checkpoint_every_epochs: raw.storage.checkpoint_every_epochs,
                    min_free_bytes: raw.storage.min_free_gib.checked_mul(1 << 30).ok_or_else(
                        || ConfigError::invalid("storage minimum free space overflows bytes"),
                    )?,
                },
            };
        spec.experiment_fingerprint = manifest::fingerprint(&spec);
        Ok(spec)
    }
}
