//! Resident execution of the unchanged serial reference walk.
use crate::{
    DecisionKey, PathEdge, Row, RunLimits, SerialRun, TrainError, adapter, map,
    serial::{self, FrozenRows, RunCounters, RunIdentity, TraceEvent},
};
use rinnegan_abstraction::{artifact::VerifiedArtifact, cache::AssignmentCache};
use rinnegan_cards::{Deal, deal};
use rinnegan_game::{Action, Chips, Seat, Street, ValidatedRules};
use rinnegan_store::{
    Edge, PackedKey, RegretFormat, RegretView, StoreError,
    arena::{ActionToken, LogicalKey, LogicalRow, Namespace, ResidentStore, StoreReport, Update},
    capacity::ResidentLimits,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    digest::{self, LogicalHasher},
    epoch::{self, EpochExecutor, EpochOptions, EpochReport, WorkerVariant},
    micro_io::CodecError,
    reduce,
    variant::{LearningVariant, contract_for_variant},
    worker,
};

#[path = "resident_targeted.rs"]
mod resident_targeted;
pub use resident_targeted::{ForkIdentity, ProvenanceRow, TARGETED_STATE_MAX_BYTES};
use resident_targeted::{TargetedCheckpoint, TargetedRun};

const CHECKPOINT_CONTRACT: &str = "resident-r0-v1/external-sampling/current-v1/f64-le/no-pruning/1-worker/1-pass-chunk/1-pass-epoch/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0";
/// Includes two bounded path/action records, legal replay, JSON metadata and
/// buffering used by the policy verifier. Canonical traversal scratch belongs
/// to the store's merge category independently of this charge.
pub const RESIDENT_CHECKPOINT_OTHER_SCRATCH: usize = 64 * 1024;

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct DigestTimings {
    /// Canonical traversal, validation and hashing, excluding timed replays.
    pub canonical_nanos: u128,
    pub legality_replay_nanos: u128,
    pub legality_replays: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointState {
    contract: String,
    averaging: bool,
    snapshots: [(); 0],
    identity: RunIdentity,
    limits: RunLimits,
    trainer_generation: u64,
    committed_epoch: u64,
    next_pass: u64,
    seat_passes: [u64; 6],
    counters: RunCounters,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    epoch_passes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    logical_chunk: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reduction_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    regret_format: Option<RegretFormat>,
    #[serde(default, skip_serializing_if = "LearningVariant::is_r1")]
    variant: LearningVariant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    targeted: Option<TargetedCheckpoint>,
}

impl CheckpointState {
    fn decode(
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
        format: RegretFormat,
    ) -> Result<Self, TrainError> {
        // The store bounds the complete manifest before parsing. Deserialize
        // directly from the borrowed JSON value without copying its tree.
        let state = Self::deserialize(metadata)?;
        if state.identity != identity || state.limits != limits {
            return Err(TrainError::Invalid("checkpoint trainer identity or limits"));
        }
        if state.regret_format
            != match format {
                RegretFormat::F64 => None,
                compact => Some(compact),
            }
        {
            return Err(TrainError::Invalid("checkpoint regret format"));
        }
        let epoch_passes = match state.contract.as_str() {
            CHECKPOINT_CONTRACT
                if format == RegretFormat::F64
                    && state.epoch_passes.is_none()
                    && state.logical_chunk.is_none()
                    && state.reduction_version.is_none()
                    && state.variant.is_r1() =>
            {
                1
            }
            contract
                if state.epoch_passes.is_some_and(|passes| {
                    contract_for_variant(passes, format, state.variant)
                        .is_ok_and(|expected| expected == contract)
                        && identity.stop_after_passes.is_multiple_of(passes)
                }) && state.logical_chunk == Some(epoch::CHUNK_PASSES)
                    && state.reduction_version == Some(1) =>
            {
                state.epoch_passes.expect("validated epoch width")
            }
            _ => return Err(TrainError::Invalid("checkpoint trainer convention")),
        };
        if state.averaging
            || state.trainer_generation != state.committed_epoch
            || state.committed_epoch.checked_mul(epoch_passes) != Some(state.next_pass)
        {
            return Err(TrainError::Invalid(
                "checkpoint committed epoch or generation",
            ));
        }
        if state.variant == LearningVariant::R2
            && identity.stop_after_passes / epoch_passes > u64::from(u32::MAX)
        {
            return Err(TrainError::Invalid("R2 epoch timestamp horizon"));
        }
        state.progress().validate_boundary()?;
        if let Some(config) = state.variant.pruning() {
            // Complete frozen epochs give every seat exactly one visit during
            // each forced six-pass block and sixteen during a warmup epoch.
            let expected_warmup =
                state.committed_epoch.min(config.warmup_epochs) * (epoch_passes / 6);
            let expected_forced = state.committed_epoch.saturating_sub(config.warmup_epochs)
                / config.forced_interval_epochs;
            if state.counters.pruning_passes.warmup != [expected_warmup; 6]
                || state.counters.pruning_passes.forced != [expected_forced; 6]
                || (state.next_pass != 0 && state.counters.pruning_passes.is_zero())
            {
                return Err(TrainError::Invalid("checkpoint pruning schedule counters"));
            }
        } else if !state.counters.pruning_passes.is_zero()
            || state
                .counters
                .streets
                .iter()
                .any(|street| !street.pruning.is_zero())
        {
            return Err(TrainError::Invalid(
                "pruning counters on unpruned checkpoint",
            ));
        }
        Ok(state)
    }

    fn progress(&self) -> SerialRun {
        // Metadata-only reference value shares the established validation
        // rules; the intentionally empty map never allocates.
        SerialRun {
            identity: self.identity,
            limits: self.limits,
            rows: Default::default(),
            next_pass: self.next_pass,
            seat_passes: self.seat_passes,
            counters: self.counters,
        }
    }
}

fn digest_error(error: CodecError) -> TrainError {
    match error {
        CodecError::Train(error) => error,
        CodecError::Io(error) => TrainError::Io(error),
        CodecError::Invalid(reason) => TrainError::Invalid(reason),
        CodecError::Allocation => TrainError::Limit("logical digest allocation"),
    }
}

pub(crate) fn capacity(
    component: &'static str,
    required: usize,
    available: usize,
) -> Result<(), TrainError> {
    if required > available {
        return Err(StoreError::Capacity {
            component,
            shard: None,
            required: required as u64,
            available: available as u64,
        }
        .into());
    }
    Ok(())
}

pub fn namespace(identity: RunIdentity) -> Namespace {
    Namespace {
        rules: identity.rules,
        menu: identity.menu,
        artifact: identity.artifact,
        buckets: [169, 4, 4, 4],
    }
}

pub fn namespace_with_buckets(
    identity: RunIdentity,
    buckets: [u16; 3],
) -> Result<Namespace, TrainError> {
    let [flop, turn, river] = adapter::supported_buckets(buckets)?;
    Ok(Namespace {
        buckets: [169, flop, turn, river],
        ..namespace(identity)
    })
}

pub(crate) fn action_token(action: Action) -> ActionToken {
    let (tag, total) = match action {
        Action::Fold => (0, 0),
        Action::Check => (1, 0),
        Action::Call => (2, 0),
        Action::RaiseTo(chips) => (3, chips.get()),
    };
    ActionToken { tag, total }
}

fn action_from_token(token: &ActionToken) -> Result<Action, TrainError> {
    match (token.tag, token.total) {
        (0, 0) => Ok(Action::Fold),
        (1, 0) => Ok(Action::Check),
        (2, 0) => Ok(Action::Call),
        (3, total) => Ok(Action::RaiseTo(Chips::new(total))),
        _ => Err(TrainError::Invalid("resident action token")),
    }
}

fn actions_from_tokens(tokens: &[ActionToken]) -> Result<Vec<Action>, TrainError> {
    tokens.iter().map(action_from_token).collect()
}

pub(crate) fn to_key(key: &DecisionKey) -> LogicalKey {
    LogicalKey {
        actor: key.actor.index() as u8,
        street: map::street_index(key.street) as u8,
        bucket: key.bucket,
        path: key
            .path
            .iter()
            .map(|edge| match *edge {
                PathEdge::ActionOrdinal(a) => Edge::Action(a),
                PathEdge::Street(s) => Edge::Street(map::street_index(s) as u8),
            })
            .collect(),
    }
}

fn street(index: u8) -> Result<Street, TrainError> {
    match index {
        0 => Ok(Street::Preflop),
        1 => Ok(Street::Flop),
        2 => Ok(Street::Turn),
        3 => Ok(Street::River),
        _ => Err(TrainError::Invalid("resident street")),
    }
}

fn from_key(key: LogicalKey) -> Result<DecisionKey, TrainError> {
    Ok(DecisionKey {
        actor: *Seat::ORDER
            .get(usize::from(key.actor))
            .ok_or(TrainError::Invalid("resident actor"))?,
        street: street(key.street)?,
        bucket: key.bucket,
        path: key
            .path
            .into_iter()
            .map(|edge| match edge {
                Edge::Action(a) => Ok(PathEdge::ActionOrdinal(a)),
                Edge::Street(s) => Ok(PathEdge::Street(street(s)?)),
            })
            .collect::<Result<Vec<_>, TrainError>>()?
            .into_boxed_slice()
            .into_vec(),
    })
}

fn logical_row(key: &DecisionKey, row: &Row) -> LogicalRow {
    LogicalRow {
        key: to_key(key),
        actions: row.actions.iter().copied().map(action_token).collect(),
        regrets: row.regrets.clone(),
    }
}

struct ResidentReader<'a>(&'a ResidentStore);
impl FrozenRows for ResidentReader<'_> {
    fn regrets(
        &self,
        key: &DecisionKey,
        actions: &[Action],
    ) -> Result<Option<RegretView<'_>>, TrainError> {
        let key = to_key(key);
        let tokens: Vec<_> = actions.iter().copied().map(action_token).collect();
        Ok(self.0.read_typed(&key, &tokens)?)
    }
}

/// Report only the independently traversed pass. Physical capacities are
/// exposed separately from reference-format comparison state.
#[derive(Debug, Serialize)]
pub struct ResidentPassReport {
    pub pass: u64,
    pub target: Seat,
    pub utility: f64,
    pub counters: RunCounters,
    pub peak_scratch_bytes: usize,
    pub trace_digest: String,
    pub trace: Vec<TraceEvent>,
}

/// Canonical sidecar row. I32 and f32 raw bits occupy the low 32 bits,
/// interpreted according to the format tag. Probabilities retain exact f64 bits.
#[derive(Debug, Serialize)]
pub struct NumericPolicyRow<'a> {
    pub key: &'a DecisionKey,
    pub actions: &'a [Action],
    pub regret_format: RegretFormat,
    pub raw_regret_bits: Vec<u64>,
    pub probability_bits: Vec<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_materialized_epoch: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_regret_bits: Option<Vec<u64>>,
}

pub struct ResidentRun {
    identity: RunIdentity,
    limits: RunLimits,
    resident_limits: ResidentLimits,
    store: ResidentStore,
    seat_passes: [u64; 6],
    counters: RunCounters,
    import_scratch_bytes: usize,
    peak_worker_bytes: usize,
    card_bytes: usize,
    epoch_passes: u64,
    variant: LearningVariant,
    targeted: Option<Box<TargetedRun>>,
}

// The embedded prefix and shard metadata belongs to the history and index
// categories respectively. Only the remaining inline bytes count as Other.
const COORDINATOR_METADATA: usize = size_of::<ResidentRun>() - size_of::<ResidentStore>();
const RESIDENT_OTHER_METADATA: usize = COORDINATOR_METADATA + ResidentStore::other_metadata_bytes();

impl ResidentRun {
    pub fn new(
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
    ) -> Result<Self, TrainError> {
        Self::new_with_namespace(
            identity,
            limits,
            resident_limits,
            namespace(identity),
            RegretFormat::F64,
        )
    }

    fn new_with_namespace(
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        namespace: Namespace,
        format: RegretFormat,
    ) -> Result<Self, TrainError> {
        // Validate identical logical metadata once using the empty oracle state.
        SerialRun::new(identity, limits)?;
        capacity(
            "workers",
            limits.scratch_bytes,
            resident_limits.ledger.workers,
        )?;
        capacity("cards", limits.cache_bytes, resident_limits.ledger.cards)?;
        capacity("history depth", limits.max_path, resident_limits.max_depth)?;
        capacity(
            "other",
            RESIDENT_OTHER_METADATA,
            resident_limits.ledger.other,
        )?;
        let store = ResidentStore::new_with_format(namespace, resident_limits, format)?;
        Ok(Self {
            identity,
            limits,
            resident_limits,
            store,
            seat_passes: [0; 6],
            counters: RunCounters::default(),
            import_scratch_bytes: 0,
            peak_worker_bytes: 0,
            card_bytes: 0,
            epoch_passes: 1,
            variant: LearningVariant::R1,
            targeted: None,
        })
    }

    pub fn new_r1(
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
    ) -> Result<Self, TrainError> {
        Self::new_r1_with_schedule(identity, limits, resident_limits, epoch::EPOCH_PASSES)
    }

    pub fn new_r1_with_schedule(
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        epoch_passes: u64,
    ) -> Result<Self, TrainError> {
        Self::new_r1_with_profile(identity, limits, resident_limits, epoch_passes, [4; 3])
    }

    pub fn new_r1_with_profile(
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        epoch_passes: u64,
        buckets: [u16; 3],
    ) -> Result<Self, TrainError> {
        Self::new_r1_with_profile_and_format(
            identity,
            limits,
            resident_limits,
            epoch_passes,
            buckets,
            RegretFormat::F64,
        )
    }

    pub fn new_r1_with_profile_and_format(
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        epoch_passes: u64,
        buckets: [u16; 3],
        format: RegretFormat,
    ) -> Result<Self, TrainError> {
        Self::new_r1_with_profile_format_and_variant(
            identity,
            limits,
            resident_limits,
            epoch_passes,
            buckets,
            format,
            LearningVariant::R1,
        )
    }

    pub fn new_r1_with_profile_format_and_variant(
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        epoch_passes: u64,
        buckets: [u16; 3],
        format: RegretFormat,
        variant: LearningVariant,
    ) -> Result<Self, TrainError> {
        variant.validate(epoch_passes, format)?;
        if variant == LearningVariant::R2
            && identity.stop_after_passes / epoch_passes > u64::from(u32::MAX)
        {
            return Err(TrainError::Invalid("R2 epoch timestamp horizon"));
        }
        if !identity.stop_after_passes.is_multiple_of(epoch_passes)
            || limits.scratch_bytes > epoch::TRAVERSAL_BYTES
        {
            return Err(TrainError::Invalid("R1 stop boundary or scratch limit"));
        }
        let namespace = namespace_with_buckets(identity, buckets)?;
        let mut run =
            Self::new_with_namespace(identity, limits, resident_limits, namespace, format)?;
        run.epoch_passes = epoch_passes;
        run.variant = variant;
        Ok(run)
    }

    pub fn learning_variant(&self) -> LearningVariant {
        self.variant
    }

    pub fn regret_format(&self) -> RegretFormat {
        self.store.regret_format()
    }

    /// The historical R1 API identifies the frozen-epoch execution family.
    /// Use learning_variant() when distinguishing R1, R2 and R3 semantics.
    pub fn is_r1(&self) -> bool {
        self.epoch_passes != 1
    }

    pub fn epoch_passes(&self) -> u64 {
        self.epoch_passes
    }

    pub fn buckets(&self) -> [u16; 3] {
        let [_, flop, turn, river] = self.store.namespace().buckets;
        [flop, turn, river]
    }

    pub fn from_reference(
        run: &SerialRun,
        rules: &ValidatedRules,
        resident_limits: ResidentLimits,
    ) -> Result<Self, TrainError> {
        run.validate_run()?;
        if run.identity.rules != *rules.fingerprint().as_bytes() {
            return Err(TrainError::Invalid("resident import rules"));
        }
        capacity(
            "workers",
            run.limits.scratch_bytes,
            resident_limits.ledger.workers,
        )?;
        capacity(
            "cards",
            run.limits.cache_bytes,
            resident_limits.ledger.cards,
        )?;
        capacity(
            "history depth",
            run.limits.max_path,
            resident_limits.max_depth,
        )?;
        let usage = map::usage(&run.rows, run.limits)?;
        // Conservative simultaneous overlap: decoded reference rows, logical
        // conversion and store import copy. Store charges slab/preparation
        // capacities independently. Reject before allocating converted rows.
        let overlap = usage
            .bytes
            .checked_mul(3)
            .and_then(|n| n.checked_add(64 * 1024))
            .ok_or(TrainError::Limit("resident import accounting"))?;
        capacity(
            "other",
            overlap
                .checked_add(RESIDENT_OTHER_METADATA)
                .ok_or(TrainError::Limit("resident import accounting"))?,
            resident_limits.ledger.other,
        )?;
        let mut rows = Vec::new();
        rows.try_reserve_exact(run.rows.len())
            .map_err(|_| TrainError::Limit("resident import rows"))?;
        for (key, row) in &run.rows {
            adapter::validate_key_and_actions(key, &row.actions, rules)?;
            rows.push(logical_row(key, row));
        }
        let store = ResidentStore::import(
            namespace(run.identity),
            resident_limits,
            &rows,
            run.next_pass,
            run.next_pass,
        )?;
        Ok(Self {
            identity: run.identity,
            limits: run.limits,
            resident_limits,
            store,
            seat_passes: run.seat_passes,
            counters: run.counters,
            import_scratch_bytes: overlap,
            peak_worker_bytes: 0,
            card_bytes: 0,
            epoch_passes: 1,
            variant: LearningVariant::R1,
            targeted: None,
        })
    }

    /// Borrow the frozen, committed store. No pending traversal or mutation
    /// can coexist with the immutable borrow used during publication.
    pub fn store(&self) -> &ResidentStore {
        &self.store
    }

    fn admit_checkpoint_scratch(&self) -> Result<(), TrainError> {
        capacity(
            "other",
            RESIDENT_OTHER_METADATA
                .checked_add(RESIDENT_CHECKPOINT_OTHER_SCRATCH)
                .and_then(|bytes| {
                    bytes.checked_add(
                        self.targeted
                            .as_ref()
                            .map_or(0, |state| state.bytes().saturating_mul(4)),
                    )
                })
                .ok_or(TrainError::Limit("checkpoint scratch accounting"))?,
            self.resident_limits.ledger.other,
        )?;
        Ok(())
    }

    pub fn checkpoint_metadata(&self) -> Result<Value, TrainError> {
        self.admit_checkpoint_scratch()?;
        let state = CheckpointState {
            contract: if self.is_r1() {
                contract_for_variant(self.epoch_passes, self.regret_format(), self.variant)?
            } else {
                CHECKPOINT_CONTRACT.to_owned()
            },
            averaging: false,
            snapshots: [],
            identity: self.identity,
            limits: self.limits,
            trainer_generation: self.generation(),
            committed_epoch: self.generation(),
            next_pass: self.next_pass(),
            seat_passes: self.seat_passes,
            counters: self.counters,
            epoch_passes: self.is_r1().then_some(self.epoch_passes),
            logical_chunk: self.is_r1().then_some(epoch::CHUNK_PASSES),
            reduction_version: self.is_r1().then_some(1),
            variant: self.variant,
            targeted: self.targeted.as_ref().map(|state| state.checkpoint.clone()),
            regret_format: match self.regret_format() {
                RegretFormat::F64 => None,
                compact => Some(compact),
            },
        };
        state.progress().validate_boundary()?;
        Ok(serde_json::to_value(state)?)
    }

    pub fn validate_checkpoint_metadata(
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
    ) -> Result<(), TrainError> {
        Self::validate_checkpoint_metadata_with_format(
            metadata,
            identity,
            limits,
            RegretFormat::F64,
        )
    }

    pub fn validate_checkpoint_metadata_with_format(
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
        format: RegretFormat,
    ) -> Result<(), TrainError> {
        Self::validate_checkpoint_metadata_with_variant(
            metadata,
            identity,
            limits,
            format,
            LearningVariant::R1,
        )
    }

    pub fn validate_checkpoint_metadata_with_variant(
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
        format: RegretFormat,
        variant: LearningVariant,
    ) -> Result<(), TrainError> {
        let state = CheckpointState::decode(metadata, identity, limits, format)?;
        if state.variant != variant || state.targeted.is_some() {
            return Err(TrainError::Invalid("checkpoint learning variant"));
        }
        Ok(())
    }

    pub fn validate_targeted_checkpoint_metadata(
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
        expected: &ForkIdentity,
    ) -> Result<(), TrainError> {
        let state = CheckpointState::decode(metadata, identity, limits, RegretFormat::F64)?;
        if state.variant != LearningVariant::R1
            || state.targeted.as_ref().map(|cp| &cp.identity) != Some(expected)
        {
            return Err(TrainError::Invalid("targeted checkpoint binding"));
        }
        Ok(())
    }

    /// Install a reconstructed store only after metadata, legal paths, row
    /// counts, counters and the canonical bitwise digest agree.
    pub fn from_checkpoint(
        store: ResidentStore,
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        rules: &ValidatedRules,
        logical_digest: &str,
    ) -> Result<Self, TrainError> {
        Self::from_checkpoint_with_profile(
            store,
            metadata,
            identity,
            limits,
            resident_limits,
            rules,
            logical_digest,
            [4; 3],
        )
    }

    #[allow(clippy::too_many_arguments)] // Bind caller's validated profile to restored storage.
    pub fn from_checkpoint_with_profile(
        store: ResidentStore,
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        rules: &ValidatedRules,
        logical_digest: &str,
        buckets: [u16; 3],
    ) -> Result<Self, TrainError> {
        Self::from_checkpoint_with_profile_timed(
            store,
            metadata,
            identity,
            limits,
            resident_limits,
            rules,
            logical_digest,
            buckets,
        )
        .map(|(run, _)| run)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_checkpoint_with_profile_timed(
        store: ResidentStore,
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        rules: &ValidatedRules,
        logical_digest: &str,
        buckets: [u16; 3],
    ) -> Result<(Self, DigestTimings), TrainError> {
        Self::from_checkpoint_targeted_timed(
            store,
            metadata,
            identity,
            limits,
            resident_limits,
            rules,
            logical_digest,
            buckets,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_checkpoint_targeted_timed(
        store: ResidentStore,
        metadata: &Value,
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        rules: &ValidatedRules,
        logical_digest: &str,
        buckets: [u16; 3],
        expected_fork: Option<&ForkIdentity>,
    ) -> Result<(Self, DigestTimings), TrainError> {
        let state = CheckpointState::decode(metadata, identity, limits, store.regret_format())?;
        if state.targeted.as_ref().map(|cp| &cp.identity) != expected_fork {
            return Err(TrainError::Invalid("targeted checkpoint binding"));
        }
        if store.namespace() != namespace_with_buckets(identity, buckets)?
            || (state.epoch_passes.is_none() && buckets != [4; 3])
            || store.limits() != resident_limits
            || identity.rules != *rules.fingerprint().as_bytes()
            || store.generation() != state.trainer_generation
            || store.next_pass() != state.next_pass
        {
            return Err(TrainError::Invalid("resident checkpoint state binding"));
        }
        capacity(
            "workers",
            limits.scratch_bytes,
            resident_limits.ledger.workers,
        )?;
        capacity("cards", limits.cache_bytes, resident_limits.ledger.cards)?;
        capacity("history depth", limits.max_path, resident_limits.max_depth)?;
        let mut run = Self {
            identity,
            limits,
            resident_limits,
            store,
            seat_passes: state.seat_passes,
            counters: state.counters,
            import_scratch_bytes: RESIDENT_CHECKPOINT_OTHER_SCRATCH,
            peak_worker_bytes: 0,
            card_bytes: 0,
            epoch_passes: state.epoch_passes.unwrap_or(1),
            variant: state.variant,
            targeted: None,
        };
        if let Some(cp) = state.targeted {
            run.targeted = Some(Box::new(TargetedRun::restore(cp, &run, rules)?));
        }
        let (actual_digest, timings) = run.digest_with_validation(Some(rules))?;
        if actual_digest != logical_digest {
            return Err(TrainError::Invalid("resident checkpoint logical digest"));
        }
        Ok((run, timings))
    }

    /// Re-root a checked offline conversion at the source's committed boundary.
    /// The caller must independently verify the immutable f64 source digest and
    /// derive a distinct diagnostic experiment identity from that source.
    #[allow(clippy::too_many_arguments)]
    pub fn from_diagnostic_conversion(
        store: ResidentStore,
        source_metadata: &Value,
        source_identity: RunIdentity,
        diagnostic_identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
        rules: &ValidatedRules,
        buckets: [u16; 3],
    ) -> Result<Self, TrainError> {
        let state =
            CheckpointState::decode(source_metadata, source_identity, limits, RegretFormat::F64)?;
        if state.targeted.is_some()
            || state.epoch_passes.is_none()
            || !state.variant.is_r1()
            || store.regret_format() == RegretFormat::DiscountedF64
            || source_identity.experiment == diagnostic_identity.experiment
            || (RunIdentity {
                experiment: diagnostic_identity.experiment,
                ..source_identity
            }) != diagnostic_identity
            || store.regret_format() == RegretFormat::F64
            || store.namespace() != namespace_with_buckets(diagnostic_identity, buckets)?
            || store.limits() != resident_limits
            || diagnostic_identity.rules != *rules.fingerprint().as_bytes()
            || store.generation() != state.trainer_generation
            || store.next_pass() != state.next_pass
        {
            return Err(TrainError::Invalid("diagnostic conversion state binding"));
        }
        capacity(
            "workers",
            limits.scratch_bytes,
            resident_limits.ledger.workers,
        )?;
        capacity("cards", limits.cache_bytes, resident_limits.ledger.cards)?;
        capacity("history depth", limits.max_path, resident_limits.max_depth)?;
        let run = Self {
            identity: diagnostic_identity,
            limits,
            resident_limits,
            store,
            seat_passes: state.seat_passes,
            counters: state.counters,
            import_scratch_bytes: RESIDENT_CHECKPOINT_OTHER_SCRATCH,
            peak_worker_bytes: 0,
            card_bytes: 0,
            epoch_passes: state.epoch_passes.expect("validated R1 schedule"),
            variant: LearningVariant::R1,
            targeted: None,
        };
        run.digest_with_validation(Some(rules))?;
        Ok(run)
    }

    /// Canonical traversal expands one bounded key and action layout at a
    /// time. Regrets remain borrowed from their final slab.
    pub fn visit_typed_rows<E: From<TrainError> + From<StoreError>>(
        &self,
        mut visit: impl FnMut(&DecisionKey, &[Action], RegretView<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        self.admit_checkpoint_scratch()?;
        let mut key = DecisionKey {
            path: Vec::new(),
            street: Street::Preflop,
            actor: Seat::ORDER[0],
            bucket: 0,
        };
        key.path
            .try_reserve_exact(self.limits.max_path)
            .map_err(|_| TrainError::Limit("resident canonical key"))?;
        let mut layout = [Action::Fold; rinnegan_abstraction::MAX_MENU_WIDTH];
        self.store
            .visit_canonical_typed(|path: &[Edge], packed: PackedKey, actions, regrets| {
                if path.len() > self.limits.max_path || actions.len() > layout.len() {
                    return Err(TrainError::Invalid("resident canonical row bounds").into());
                }
                key.path.clear();
                for edge in path {
                    key.path.push(match *edge {
                        Edge::Action(a) => PathEdge::ActionOrdinal(a),
                        Edge::Street(s) => PathEdge::Street(street(s)?),
                    });
                }
                key.street = street(packed.street())?;
                key.actor = *Seat::ORDER
                    .get(usize::from(packed.actor()))
                    .ok_or(TrainError::Invalid("resident actor"))?;
                key.bucket = packed.bucket();
                for (action, token) in layout.iter_mut().zip(actions) {
                    *action = action_from_token(token)?;
                }
                visit(&key, &layout[..actions.len()], regrets)
            })
    }

    /// Stream one canonical record at a time for exact regret and full-precision
    /// policy comparisons. The caller owns sidecar publication and output quota.
    pub fn stream_numeric_rows(
        &self,
        mut emit: impl FnMut(&NumericPolicyRow<'_>) -> Result<(), TrainError>,
    ) -> Result<(), TrainError> {
        self.visit_typed_rows(|key, actions, regrets| {
            let probabilities = serial::regret_policy(regrets)?;
            let raw_regret_bits = match regrets {
                RegretView::F64(values) | RegretView::DiscountedF64 { values, .. } => {
                    values.iter().map(|value| value.to_bits()).collect()
                }
                RegretView::F32(values) => values
                    .iter()
                    .map(|value| u64::from(value.to_bits()))
                    .collect(),
                RegretView::I32 { units, .. } => units
                    .iter()
                    .map(|unit| u64::from(u32::from_le_bytes(unit.to_le_bytes())))
                    .collect(),
            };
            emit(&NumericPolicyRow {
                key,
                actions,
                regret_format: self.regret_format(),
                raw_regret_bits,
                probability_bits: probabilities.iter().map(|p| p.to_bits()).collect(),
                last_materialized_epoch: match regrets {
                    RegretView::DiscountedF64 { last_epoch, .. } => Some(last_epoch),
                    _ => None,
                },
                effective_regret_bits: matches!(regrets, RegretView::DiscountedF64 { .. })
                    .then(|| regrets.to_vec().into_iter().map(f64::to_bits).collect()),
            })
        })
    }

    pub fn logical_digest(&self) -> Result<String, TrainError> {
        self.logical_digest_timed().map(|(digest, _)| digest)
    }

    pub fn logical_digest_timed(&self) -> Result<(String, DigestTimings), TrainError> {
        self.digest_with_validation(None)
    }

    /// Canonical effective values and legacy learning counters, with a neutral
    /// experiment identity, for same-input variant parity diagnostics.
    pub fn semantic_digest(&self) -> Result<String, TrainError> {
        self.digest_rows(None, true).map(|(digest, _)| digest)
    }

    fn digest_with_validation(
        &self,
        rules: Option<&ValidatedRules>,
    ) -> Result<(String, DigestTimings), TrainError> {
        self.digest_rows(rules, false)
    }

    fn digest_rows(
        &self,
        rules: Option<&ValidatedRules>,
        semantic: bool,
    ) -> Result<(String, DigestTimings), TrainError> {
        self.admit_checkpoint_scratch()?;
        let started = std::time::Instant::now();
        let detailed = std::env::var("RINNEGAN_M11_5_PROFILE").as_deref() != Ok("0");
        let baseline = std::env::var("RINNEGAN_M11_5_BASELINE_REPLAY").as_deref() == Ok("1");
        let mut timings = DigestTimings::default();
        let progress = SerialRun {
            identity: self.identity,
            limits: self.limits,
            rows: Default::default(),
            next_pass: self.next_pass(),
            seat_passes: self.seat_passes,
            counters: self.counters,
        };
        progress.validate_boundary()?;
        let mut writer = if semantic {
            LogicalHasher::new_semantic()
        } else if !self.variant.is_r1() {
            LogicalHasher::new_variant(&contract_for_variant(
                self.epoch_passes,
                self.regret_format(),
                self.variant,
            )?)
        } else {
            match self.regret_format() {
                RegretFormat::I32 { units_per_chip } => {
                    LogicalHasher::new_r1_integer(units_per_chip, self.epoch_passes)
                }
                RegretFormat::F32 => LogicalHasher::new_r1_f32(self.epoch_passes),
                RegretFormat::F64 if self.is_r1() => LogicalHasher::new_r1(),
                RegretFormat::F64 => LogicalHasher::new(),
                RegretFormat::DiscountedF64 => {
                    return Err(TrainError::Invalid("R2 digest requires variant"));
                }
            }
        };
        let identity = if semantic {
            RunIdentity {
                experiment: [0; 32],
                ..self.identity
            }
        } else {
            self.identity
        };
        digest::write_identity(&mut writer, &identity).map_err(digest_error)?;
        if self.is_r1() {
            digest::write_u64(&mut writer, self.generation()).map_err(digest_error)?;
        } else {
            digest::write_limits(&mut writer, &self.limits).map_err(digest_error)?;
        }
        digest::write_u64(&mut writer, self.next_pass()).map_err(digest_error)?;
        for count in self.seat_passes {
            digest::write_u64(&mut writer, count).map_err(digest_error)?;
        }
        digest::write_counters(&mut writer, &self.counters).map_err(digest_error)?;
        // R3-specific counters are excluded from cross-variant semantic
        // comparisons, but bound to the exact variant checkpoint digest.
        if !semantic && self.variant.pruning().is_some() {
            digest::write_pruning_counters(&mut writer, &self.counters).map_err(digest_error)?;
        }
        let row_count = u64::try_from(self.store.row_count())
            .map_err(|_| TrainError::Numeric("resident row count"))?;
        digest::write_u64(&mut writer, row_count).map_err(digest_error)?;
        let mut rows_by_street = [0u64; 4];
        let mut slots_by_street = [0u64; 4];
        let mut replay_path = Vec::new();
        if rules.is_some() && !baseline {
            replay_path
                .try_reserve_exact(self.limits.max_path)
                .map_err(|_| TrainError::Limit("resident replay path"))?;
        }
        let mut replayed = None;
        self.visit_typed_rows(|key, actions, regrets| -> Result<(), TrainError> {
            adapter::validate_key_with_buckets(key, self.limits.max_path, self.buckets())?;
            if let Some(rules) = rules {
                if baseline {
                    let replay_started = detailed.then(std::time::Instant::now);
                    adapter::validate_key_and_actions_with_buckets(
                        key,
                        actions,
                        rules,
                        self.buckets(),
                    )?;
                    timings.legality_replays += 1;
                    timings.legality_replay_nanos +=
                        replay_started.map_or(0, |start| start.elapsed().as_nanos());
                } else {
                    // Canonical rows are grouped by history. Replay using the first
                    // row, then check every subsequent decision identity and menu.
                    if replayed.is_none() || replay_path != key.path {
                        let replay_started = detailed.then(std::time::Instant::now);
                        let menu = adapter::replay_menu(key, rules)?;
                        timings.legality_replays += 1;
                        timings.legality_replay_nanos +=
                            replay_started.map_or(0, |start| start.elapsed().as_nanos());
                        replay_path.clone_from(&key.path);
                        replayed = Some((key.street, key.actor, menu));
                    }
                    let (street, actor, menu) = replayed.as_ref().expect("replayed history");
                    if *street != key.street || *actor != key.actor {
                        return Err(TrainError::Invalid("path decision identity mismatch"));
                    }
                    if menu.is_forced() || menu.actions() != actions {
                        return Err(TrainError::Invalid("regenerated action ordering mismatch"));
                    }
                }
            }
            if actions.len() != regrets.len()
                || matches!(regrets, RegretView::F64(values) if values.iter().any(|r| !r.is_finite()))
                || matches!(regrets, RegretView::F32(values) if values.iter().any(|r| !r.is_finite()))
                || matches!(regrets, RegretView::DiscountedF64 { values, last_epoch, epoch } if last_epoch == 0 || last_epoch > epoch || values.iter().any(|r| !r.is_finite()))
            {
                return Err(TrainError::Invalid("resident checkpoint row regrets"));
            }
            let street = map::street_index(key.street);
            rows_by_street[street] = rows_by_street[street]
                .checked_add(1)
                .ok_or(TrainError::Numeric("resident row count"))?;
            slots_by_street[street] = slots_by_street[street]
                .checked_add(actions.len() as u64)
                .ok_or(TrainError::Numeric("resident slot count"))?;
            digest::write_key(&mut writer, key).map_err(digest_error)?;
            digest::write_actions(&mut writer, actions).map_err(digest_error)?;
            match regrets {
                RegretView::F64(values) => {
                    for regret in values {
                        digest::write_u64(&mut writer, regret.to_bits()).map_err(digest_error)?;
                    }
                }
                RegretView::DiscountedF64 { values, last_epoch, .. } => {
                    if semantic {
                        for value in regrets.to_vec() {
                            digest::write_u64(&mut writer, value.to_bits()).map_err(digest_error)?;
                        }
                    } else {
                        use std::io::Write;
                        writer.write_all(&last_epoch.to_le_bytes())?;
                        for value in values {
                            digest::write_u64(&mut writer, value.to_bits()).map_err(digest_error)?;
                        }
                    }
                }
                RegretView::F32(values) => {
                    use std::io::Write;
                    for regret in values {
                        writer.write_all(&regret.to_bits().to_le_bytes())?;
                    }
                }
                RegretView::I32 { units, .. } => {
                    use std::io::Write;
                    for regret in units {
                        writer.write_all(&regret.to_le_bytes())?;
                    }
                }
            }
            Ok(())
        })?;
        let actual_rows = rows_by_street.iter().sum::<u64>();
        let actual_slots = slots_by_street.iter().sum::<u64>();
        if actual_rows != row_count {
            return Err(TrainError::Invalid("resident canonical row count"));
        }
        if actual_rows > self.limits.max_rows as u64 || actual_slots > self.limits.max_slots as u64
        {
            return Err(TrainError::Limit("resident logical row or slot count"));
        }
        progress.validate_counters(rows_by_street, slots_by_street)?;
        let digest = writer.digest();
        timings.canonical_nanos = started
            .elapsed()
            .as_nanos()
            .saturating_sub(timings.legality_replay_nanos);
        Ok((digest, timings))
    }

    pub fn identity(&self) -> RunIdentity {
        self.identity
    }
    pub fn limits(&self) -> RunLimits {
        self.limits
    }
    pub fn next_pass(&self) -> u64 {
        self.store.next_pass()
    }
    pub fn seat_passes(&self) -> [u64; 6] {
        self.seat_passes
    }
    pub fn counters(&self) -> RunCounters {
        self.counters
    }
    pub fn next_deal(&self) -> Deal {
        deal(self.identity.seed, self.next_pass())
    }
    pub fn generation(&self) -> u64 {
        self.store.generation()
    }
    pub fn import_scratch_bytes(&self) -> usize {
        self.import_scratch_bytes
    }
    pub fn peak_worker_bytes(&self) -> usize {
        self.peak_worker_bytes
    }
    pub fn card_bytes(&self) -> usize {
        self.card_bytes
    }
    pub fn metrics(&self) -> StoreReport {
        self.charge_coordinator(self.store.report())
    }

    /// Cheap occupancy and charge snapshot for interval telemetry; excludes
    /// the full-table physical digest scan.
    pub fn metrics_light(&self) -> StoreReport {
        self.charge_coordinator(self.store.report_light())
    }

    fn charge_coordinator(&self, mut report: StoreReport) -> StoreReport {
        // Include only the bytes outside the embedded resident store. The
        // store already charges its prefix and shard metadata to history/index.
        let targeted_bytes = self.targeted.as_ref().map_or(0, |state| state.bytes());
        report.allocated.other = report
            .allocated
            .other
            .checked_add(COORDINATOR_METADATA + targeted_bytes)
            .expect("admitted resident metadata size fits");
        report.live.other = report
            .live
            .other
            .checked_add(COORDINATOR_METADATA + targeted_bytes)
            .expect("admitted resident metadata size fits");
        report
    }

    pub fn run_pass(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
        trace: bool,
    ) -> Result<ResidentPassReport, TrainError> {
        if self.is_r1() {
            return Err(TrainError::Invalid("R1 requires a complete epoch"));
        }
        let pass = self.next_pass();
        let card_bytes = model
            .model_bytes()
            .checked_add(model.scratch_bytes())
            .and_then(|n| n.checked_add(cache.stats().bytes))
            .ok_or(TrainError::Limit("resident cards accounting"))?;
        capacity("cards", card_bytes, self.resident_limits.ledger.cards)?;
        let mut draft = serial::walk_pass(
            &ResidentReader(&self.store),
            self.identity,
            self.limits,
            pass,
            rules,
            model,
            cache,
            trace,
            self.buckets(),
            None,
        )?;
        // Conversion vectors overlap the original deltas until preparation.
        // Use the reference conservative row charge for the conversion, and
        // keep the worker traversal and explicit store merge bounds distinct.
        let conversion = draft.updates.iter().try_fold(0usize, |sum, update| {
            // Includes logical vector headers/allocator slack and full
            // capacity of their path, action and delta element arrays.
            let bytes = 256usize
                .checked_add(update.key.path.len() * size_of::<Edge>())
                .and_then(|n| n.checked_add(update.actions.len() * size_of::<ActionToken>()))
                .and_then(|n| n.checked_add(update.deltas.len() * size_of::<f64>()))
                .ok_or(TrainError::Limit("resident conversion accounting"))?;
            sum.checked_add(bytes)
                .ok_or(TrainError::Limit("resident conversion accounting"))
        })?;
        let worker_peak = draft
            .scratch_used
            .checked_add(conversion)
            .ok_or(TrainError::Limit("resident worker accounting"))?;
        capacity("workers", worker_peak, self.resident_limits.ledger.workers)?;
        let mut updates = Vec::new();
        updates
            .try_reserve_exact(draft.updates.len())
            .map_err(|_| TrainError::Limit("resident conversion allocation"))?;
        for update in draft.updates {
            adapter::validate_key_and_actions(&update.key, &update.actions, rules)?;
            updates.push(Update {
                key: to_key(&update.key),
                actions: update.actions.iter().copied().map(action_token).collect(),
                deltas: update.deltas,
            });
        }
        let prepared = self
            .store
            .prepare(&updates, self.store.generation(), pass)?;
        for (counter, added) in draft
            .counters
            .streets
            .iter_mut()
            .zip(prepared.new_rows_by_street())
        {
            counter.new_rows = added;
        }
        let counters = self.counters.checked_add(draft.counters)?;
        let target = Seat::ORDER[(pass % 6) as usize];
        let mut seat_passes = self.seat_passes;
        seat_passes[target.index()] = seat_passes[target.index()]
            .checked_add(1)
            .ok_or(TrainError::Numeric("resident seat passes"))?;
        let report = ResidentPassReport {
            pass,
            target,
            utility: draft.utility,
            counters: draft.counters,
            peak_scratch_bytes: worker_peak,
            trace_digest: draft.trace_digest,
            trace: draft.trace,
        };
        self.store.commit(prepared)?;
        self.counters = counters;
        self.seat_passes = seat_passes;
        self.peak_worker_bytes = self.peak_worker_bytes.max(worker_peak);
        self.card_bytes = self.card_bytes.max(card_bytes);
        Ok(report)
    }

    pub fn run_epoch(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        workers: usize,
    ) -> Result<EpochReport, TrainError> {
        self.run_epoch_with_options(rules, model, workers, EpochOptions::default())
    }

    pub fn run_epoch_with_options(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        workers: usize,
        options: EpochOptions,
    ) -> Result<EpochReport, TrainError> {
        if !self.is_r1() || workers == 0 {
            return Err(TrainError::Invalid("R1 schedule or stop boundary"));
        }
        let active = workers.min(epoch::logical_chunks(self.epoch_passes)?);
        let mut executor = EpochExecutor::new(WorkerVariant::W0, active, None)?;
        self.run_epoch_with_executor_options(rules, model, workers, &mut executor, options)
    }

    pub fn run_epoch_with_executor(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        workers: usize,
        executor: &mut EpochExecutor,
    ) -> Result<EpochReport, TrainError> {
        self.run_epoch_with_executor_options(
            rules,
            model,
            workers,
            executor,
            EpochOptions::default(),
        )
    }

    pub fn run_epoch_with_executor_options(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        workers: usize,
        executor: &mut EpochExecutor,
        options: EpochOptions,
    ) -> Result<EpochReport, TrainError> {
        let first_pass = self.next_pass();
        let next_pass = first_pass
            .checked_add(self.epoch_passes)
            .ok_or(TrainError::Numeric("epoch boundary"))?;
        if !self.is_r1()
            || workers == 0
            || !first_pass.is_multiple_of(self.epoch_passes)
            || next_pass > self.identity.stop_after_passes
        {
            return Err(TrainError::Invalid("R1 schedule or stop boundary"));
        }
        if self
            .targeted_identity()
            .is_some_and(|fork| next_pass - fork.activation_pass > 12_000)
        {
            return Err(TrainError::Limit("targeted pilot pass cap"));
        }
        let logical_chunks = epoch::logical_chunks(self.epoch_passes)?;
        let active = workers.min(logical_chunks);
        executor.validate_workers(active)?;
        if adapter::model_buckets(model)? != self.buckets() {
            return Err(TrainError::Invalid("epoch card profile"));
        }
        capacity(
            "workers",
            active * (epoch::TRAVERSAL_BYTES + epoch::STACK_BYTES),
            self.resident_limits.ledger.workers,
        )?;
        capacity(
            "merge",
            logical_chunks * epoch::CHUNK_BYTES,
            self.resident_limits.ledger.merge,
        )?;
        let mut worker_limits = self.limits;
        worker_limits.cache_bytes = executor.cache_bytes(self.limits.cache_bytes);
        let card_bytes = worker_limits
            .cache_bytes
            .checked_add(model.scratch_bytes())
            .and_then(|n| n.checked_mul(active))
            .and_then(|n| n.checked_add(model.model_bytes()))
            .ok_or(TrainError::Limit("epoch card accounting"))?;
        capacity("cards", card_bytes, self.resident_limits.ledger.cards)?;
        let choice_limit = executor.choice_trace_limit();
        // Allocate each chunk a deterministic equal share independent of
        // scheduling. A too-small nonzero grant must refuse, never truncate.
        let chunk_choice_limit = choice_limit
            .saturating_sub(logical_chunks * size_of::<Vec<serial::ChoiceTrace>>())
            / logical_chunks;
        if choice_limit != 0 && chunk_choice_limit < size_of::<serial::ChoiceTraceBuffer>() {
            return Err(TrainError::Limit("choice trace budget"));
        }
        let inputs = worker::Inputs {
            view: self.store.frozen_view(),
            regret_format: self.regret_format(),
            choice_trace_limit: chunk_choice_limit,
            targeting: self.targeted.as_ref().map(|state| &state.targeting),
            identity: self.identity,
            limits: worker_limits,
            rules,
            model,
            generation: self.generation(),
            first_pass,
            epoch_passes: self.epoch_passes,
            buckets: self.buckets(),
            pruning: self
                .variant
                .pruning()
                .map(|config| {
                    crate::pruning::PruningEpoch::new(
                        config,
                        self.identity.seed,
                        first_pass,
                        self.epoch_passes,
                    )
                })
                .transpose()?,
        };
        let traversal_started = std::time::Instant::now();
        let dispatched = executor.dispatch(inputs, options)?;
        let traversal_micros =
            u64::try_from(traversal_started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let chunk_micros: Vec<_> = dispatched
            .chunks
            .iter()
            .map(|chunk| chunk.elapsed_micros)
            .collect();
        let worker_traversal_micros = chunk_micros.iter().sum();
        let reduction_started = std::time::Instant::now();
        let mut reduced = reduce::remap(
            dispatched.chunks,
            self.generation(),
            first_pass,
            self.resident_limits.ledger.merge,
            self.limits.max_path,
            self.epoch_passes,
        )?;
        let reduction_only_micros =
            u64::try_from(reduction_started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let staged_targeting =
            match (&self.targeted, &reduced.targeted) {
                (Some(state), Some(telemetry)) => Some(state.stage(
                    &self.store,
                    &reduced.updates,
                    telemetry,
                    &reduced.deal_digests,
                    self.resident_limits.ledger.other.saturating_sub(
                        RESIDENT_OTHER_METADATA + RESIDENT_CHECKPOINT_OTHER_SCRATCH,
                    ),
                )?),
                (None, None) => None,
                _ => {
                    return Err(TrainError::Invalid(
                        "missing or unexpected targeted telemetry",
                    ));
                }
            };
        let prepare_started = std::time::Instant::now();
        let prepared = if let Some(masks) = &reduced.masks {
            self.store.prepare_epoch_masked(
                &reduced.updates,
                self.generation(),
                first_pass,
                self.epoch_passes,
                reduced.probes,
                reduced.input_bytes,
                executor.numeric_trace_limit(),
                masks,
            )?
        } else {
            self.store.prepare_epoch_traced(
                &reduced.updates,
                self.generation(),
                first_pass,
                self.epoch_passes,
                reduced.probes,
                reduced.input_bytes,
                executor.numeric_trace_limit(),
            )?
        };
        if let (Some(staged), Some(current)) = (&staged_targeting, &self.targeted) {
            let actual = prepared
                .rows_after()
                .checked_sub(self.store.row_count())
                .ok_or(TrainError::Invalid("targeted row count regression"))?;
            if staged
                .provenance
                .len()
                .checked_sub(current.checkpoint.provenance.len())
                != Some(actual)
            {
                return Err(TrainError::Invalid(
                    "targeted provenance and prepared row count differ",
                ));
            }
        }
        capacity("logical rows", prepared.rows_after(), self.limits.max_rows)?;
        capacity(
            "logical slots",
            prepared.slots_after(),
            self.limits.max_slots,
        )?;
        for (counter, added) in reduced
            .counters
            .streets
            .iter_mut()
            .zip(prepared.new_rows_by_street())
        {
            counter.new_rows = added;
        }
        let counters = self.counters.checked_add(reduced.counters)?;
        let mut seat_passes = self.seat_passes;
        for count in &mut seat_passes {
            *count = count
                .checked_add(self.epoch_passes / 6)
                .ok_or(TrainError::Numeric("epoch seat passes"))?;
        }
        let peak_scratch_bytes = active * (reduced.scratch + epoch::STACK_BYTES);
        let reduction_micros =
            u64::try_from(reduction_started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let prepare_micros =
            u64::try_from(prepare_started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let merge_bytes = prepared.scratch_bytes();
        let commit_started = std::time::Instant::now();
        let numeric_trace = self.store.commit_traced(prepared)?;
        if let Some(checkpoint) = staged_targeting {
            self.targeted
                .as_mut()
                .expect("validated targeted state")
                .checkpoint = checkpoint;
        }
        let commit_micros = u64::try_from(commit_started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.counters = counters;
        self.seat_passes = seat_passes;
        self.peak_worker_bytes = self.peak_worker_bytes.max(peak_scratch_bytes);
        self.card_bytes = self.card_bytes.max(card_bytes);
        Ok(EpochReport {
            targeted: reduced.targeted,
            pruning_examples: reduced.pruning_examples,
            pruning_full_coverage: reduced.pruning_full_coverage,
            first_pass,
            next_pass,
            counters: reduced.counters,
            active_workers: active,
            peak_scratch_bytes,
            card_bytes,
            max_queue_depth: dispatched.max_queue_depth,
            reduction_micros,
            traversal_micros,
            commit_micros,
            reduction_only_micros,
            prepare_micros,
            atomic_commit_micros: commit_micros,
            executor_init_micros: dispatched.executor_init_micros,
            worker_init_micros: dispatched.worker_init_micros,
            worker_traversal_micros,
            queue_wait_micros: dispatched.queue_wait_micros,
            worker_startups: dispatched.worker_startups,
            cache_allocations: dispatched.cache_allocations,
            slowest_chunk_micros: reduced.slowest_chunk_micros,
            chunk_micros,
            cache_hits: reduced.cache_hits,
            cache_misses: reduced.cache_misses,
            cache_evictions: reduced.cache_evictions,
            deal_cache_hits: reduced.deal_cache_hits,
            assignment_micros: reduced.assignment_micros,
            lookup_micros: reduced.lookup_micros,
            trace_digests: reduced.trace_digests,
            deal_digests: reduced.deal_digests,
            numeric_trace,
            choice_trace: reduced.choice_trace,
            merge_bytes,
            peak_active_workers: dispatched.peak_active_workers,
            completion_order: dispatched.completion_order,
            delivery_order: dispatched.delivery_order,
        })
    }

    /// Diagnostic/codec bridge only. The hot walk does not expand its backing
    /// store and obtains each row independently through the frozen reader.
    pub fn expansion_scratch_bytes(&self) -> Result<usize, TrainError> {
        // Bound worst-case expanded keys and the temporary logical row vector.
        // No endpoint expansion is required by traversal.
        let count = self.store.row_count();
        count
            .checked_mul(2048)
            .and_then(|n| n.checked_add(64 * 1024))
            .ok_or(TrainError::Limit("resident expansion accounting"))
    }

    pub fn expand_reference(&self) -> Result<SerialRun, TrainError> {
        if !self.variant.is_r1() {
            return Err(TrainError::Invalid(
                "variant continuation requires its native checkpoint",
            ));
        }
        capacity(
            "other",
            self.expansion_scratch_bytes()?
                .checked_add(RESIDENT_OTHER_METADATA)
                .ok_or(TrainError::Limit("resident expansion accounting"))?,
            self.resident_limits.ledger.other,
        )?;
        let mut result = SerialRun::new(self.identity, self.limits)?;
        result.next_pass = self.next_pass();
        result.seat_passes = self.seat_passes;
        result.counters = self.counters;
        for row in self.store.expand()? {
            let key = from_key(row.key)?;
            let previous = result.rows.insert(
                key,
                Row {
                    actions: actions_from_tokens(&row.actions)?,
                    regrets: row.regrets,
                },
            );
            if previous.is_some() {
                return Err(TrainError::Invalid("duplicate expanded row"));
            }
        }
        result.validate_run()?;
        Ok(result)
    }
}
