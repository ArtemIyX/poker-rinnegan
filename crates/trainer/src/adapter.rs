//! Public-path and acting-card boundary shared by training and inference.
use crate::{DecisionKey, PathEdge, TrainError};
use rinnegan_abstraction::{
    CardInput, MAX_MENU_WIDTH, MenuId, artifact::VerifiedArtifact, cache::AssignmentCache,
};
use rinnegan_cards::deal;
use rinnegan_game::{
    Action, HandContext, Phase, PublicState, RawRules, Seat, Street, ValidatedRules, apply,
    observe_actor, reveal_next,
};

pub fn reference_rules() -> Result<ValidatedRules, TrainError> {
    Ok(RawRules {
        schema: 1,
        id: "sixmax-v1".into(),
        seats: Seat::ORDER,
        stack_chips: 10_000,
        small_blind: 50,
        big_blind: 100,
        ante: 0,
        rake: 0,
    }
    .validate()?)
}

pub fn validate_key(key: &DecisionKey, max_path: usize) -> Result<(), TrainError> {
    if key.path.len() > max_path
        || key.bucket
            >= if key.street == Street::Preflop {
                169
            } else {
                4
            }
    {
        return Err(TrainError::Invalid("invalid key length or bucket"));
    }
    let mut street = Street::Preflop;
    for edge in &key.path {
        match *edge {
            PathEdge::ActionOrdinal(index) if usize::from(index) < MAX_MENU_WIDTH => {}
            PathEdge::Street(next) if street.next() == Some(next) => street = next,
            _ => return Err(TrainError::Invalid("invalid path edge")),
        }
    }
    if street != key.street {
        return Err(TrainError::Invalid("path street mismatch"));
    }
    Ok(())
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
    // Zero heap capacity selects the uncached oracle, including bypassing the
    // inline deal-local entries. It is intentionally slower and validates parity.
    if cache.stats().bytes == 0 {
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
    validate_key(key, 244)?;
    let context = HandContext::new("reference-key-replay", deal(17, 0))?;
    let mut state = PublicState::with_context(rules, &context)?;
    for edge in &key.path {
        match (*edge, &state.snapshot().phase) {
            (PathEdge::ActionOrdinal(index), Phase::Betting { actor }) => {
                let menu = MenuId::SmallV1.generate(&state, *actor)?;
                let action = *menu
                    .actions()
                    .get(usize::from(index))
                    .ok_or(TrainError::Invalid("invalid path ordinal"))?;
                state = apply(&state, *actor, action)?;
            }
            (PathEdge::Street(street), Phase::Chance { next_street }) if street == *next_street => {
                state = reveal_next(&state, &context)?;
            }
            _ => return Err(TrainError::Invalid("path is not replayable")),
        }
    }
    if state.snapshot().street != key.street || state.snapshot().phase.actor() != Some(key.actor) {
        return Err(TrainError::Invalid("path decision identity mismatch"));
    }
    let menu = MenuId::SmallV1.generate(&state, key.actor)?;
    if menu.is_forced() || menu.actions() != actions {
        return Err(TrainError::Invalid("regenerated action ordering mismatch"));
    }
    Ok(())
}
