//! Public-path and acting-card boundary shared by training and inference.
use crate::{DecisionKey, PathEdge, TrainError};
use rinnegan_abstraction::{
    CardInput, DecisionMenu, artifact::VerifiedArtifact, cache::AssignmentCache,
};
use rinnegan_game::{Action, HandContext, PublicState, Seat, ValidatedRules, observe_actor};

use rinnegan_store::policy::{self, PolicyDecodeError};

impl From<PolicyDecodeError> for TrainError {
    fn from(error: PolicyDecodeError) -> Self {
        match error {
            PolicyDecodeError::Io(error) => Self::Io(error),
            PolicyDecodeError::Invalid(reason) | PolicyDecodeError::Incompatible(reason) => {
                Self::Invalid(reason)
            }
            PolicyDecodeError::Capacity => Self::Limit("policy decoding"),
            PolicyDecodeError::Store(error) => Self::Store(error),
            PolicyDecodeError::Rules(error) => Self::Rules(error),
            PolicyDecodeError::Game(error) => Self::Game(error),
            PolicyDecodeError::Menu(error) => Self::Menu(error),
        }
    }
}

pub fn reference_rules() -> Result<ValidatedRules, TrainError> {
    Ok(policy::reference_rules()?)
}

pub fn supported_buckets(buckets: [u16; 3]) -> Result<[u16; 3], TrainError> {
    Ok(policy::supported_buckets(buckets)?)
}

pub fn model_buckets(model: &VerifiedArtifact) -> Result<[u16; 3], TrainError> {
    let streets = &model.manifest().streets;
    if streets.len() != 3 {
        return Err(TrainError::Invalid("unsupported trainer card artifact"));
    }
    supported_buckets([streets[0].buckets, streets[1].buckets, streets[2].buckets])
}

pub fn validate_key(key: &DecisionKey, max_path: usize) -> Result<(), TrainError> {
    validate_key_with_buckets(key, max_path, [4; 3])
}

pub(crate) fn validate_key_with_buckets(
    key: &DecisionKey,
    max_path: usize,
    buckets: [u16; 3],
) -> Result<(), TrainError> {
    Ok(policy::validate_key(key, max_path, buckets)?)
}

pub(crate) fn observation(
    state: &PublicState,
    context: &HandContext,
    actor: Seat,
) -> Result<CardInput, TrainError> {
    Ok(CardInput::try_from(&observe_actor(
        state,
        context.deal(),
        actor,
    )?)?)
}

pub fn decision_key(
    state: &PublicState,
    context: &HandContext,
    actor: Seat,
    path: &[PathEdge],
    model: &VerifiedArtifact,
    cache: &mut AssignmentCache,
) -> Result<DecisionKey, TrainError> {
    let input = observation(state, context, actor)?;
    let bucket = bucket(model, cache, &input)?;
    Ok(DecisionKey {
        path: path.to_vec(),
        street: input.street(),
        actor,
        bucket,
    })
}

pub(crate) fn bucket(
    model: &VerifiedArtifact,
    cache: &mut AssignmentCache,
    input: &CardInput,
) -> Result<u16, TrainError> {
    // Zero heap capacity normally selects the uncached oracle. The explicit
    // deal-local-only experiment retains the four inline entries at zero heap.
    if cache.stats().bytes == 0 && !cache.deal_local_only() {
        Ok(model.assign(input)?.bucket)
    } else {
        Ok(cache.assign(model, input)?.assignment.bucket)
    }
}

/// Replay board-independent public betting from genesis using a legal fixed
/// representative deal. Every ordinal must regenerate and be selectable.
pub fn validate_key_and_actions(
    key: &DecisionKey,
    actions: &[Action],
    rules: &ValidatedRules,
) -> Result<(), TrainError> {
    validate_key_and_actions_with_buckets(key, actions, rules, [4; 3])
}

pub(crate) fn validate_key_and_actions_with_buckets(
    key: &DecisionKey,
    actions: &[Action],
    rules: &ValidatedRules,
    buckets: [u16; 3],
) -> Result<(), TrainError> {
    Ok(policy::validate_key_and_actions(
        key, actions, rules, buckets,
    )?)
}

/// The exact replayed decision for a validated public history.
pub(crate) fn replay_menu(
    key: &DecisionKey,
    rules: &ValidatedRules,
) -> Result<DecisionMenu, TrainError> {
    Ok(policy::replay_menu(key, rules)?)
}

/// Recover the board-independent public betting state for diagnostics.
pub fn replay_state(key: &DecisionKey, rules: &ValidatedRules) -> Result<PublicState, TrainError> {
    Ok(policy::replay_state(key, rules)?)
}
