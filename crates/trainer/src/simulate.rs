//! Independent read-only micro policy play using exact public game transitions.
use rinnegan_abstraction::{artifact::VerifiedArtifact, cache::AssignmentCache};
use rinnegan_cards::{Card, Deal, Deck, Stream, StreamDomain};
use rinnegan_cfr::sample::choose_weighted;
use rinnegan_game::{
    Action, HandContext, Phase, PublicEvent, PublicState, Seat, Street, ValidatedRules, apply,
    reveal_next, settle, state_digest,
};
use serde::Serialize;

use crate::{
    map::street_index,
    policy::{IndexedPolicy, Lookup, LookupCategory, Policy, PolicyError, observed_ordinal},
};

#[derive(Clone, Debug, Serialize)]
pub struct ActionTrace {
    pub street: Street,
    pub actor: Seat,
    pub before: String,
    #[serde(flatten)]
    pub lookup: Lookup,
    pub ordinal: u8,
    pub draw_unit53: Option<u64>,
    pub chosen: Action,
    pub transfer: u64,
    pub after: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct BoardTransition {
    pub street: Street,
    pub board: Vec<Card>,
    pub after: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Coverage {
    pub street: Street,
    pub exact: u64,
    pub unseen_history: u64,
    pub unseen_bucket: u64,
    pub undefined_average: u64,
    pub forced: u64,
    pub rate: Option<f64>,
}

impl Coverage {
    fn new(street: Street) -> Self {
        Self {
            street,
            exact: 0,
            unseen_history: 0,
            unseen_bucket: 0,
            undefined_average: 0,
            forced: 0,
            rate: None,
        }
    }

    fn observe(&mut self, category: LookupCategory) -> Result<(), PolicyError> {
        let n = match category {
            LookupCategory::Exact => &mut self.exact,
            LookupCategory::UnseenHistory => &mut self.unseen_history,
            LookupCategory::UnseenBucket => &mut self.unseen_bucket,
            LookupCategory::UndefinedAverage => &mut self.undefined_average,
            LookupCategory::Forced => &mut self.forced,
        };
        *n = n.checked_add(1).ok_or(PolicyError::Capacity)?;
        Ok(())
    }

    fn finish(&mut self) -> Result<(), PolicyError> {
        let denominator = self
            .exact
            .checked_add(self.unseen_history)
            .and_then(|n| n.checked_add(self.unseen_bucket))
            .and_then(|n| n.checked_add(self.undefined_average))
            .ok_or(PolicyError::Capacity)?;
        self.rate = (denominator != 0).then(|| self.exact as f64 / denominator as f64);
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PlayReport {
    pub policy_id: &'static str,
    pub street_policy_ids: [&'static str; 4],
    pub policy_digest: String,
    pub source_boundary: u64,
    pub seed: u64,
    pub deal_index: u64,
    pub actions: Vec<ActionTrace>,
    pub board_transitions: Vec<BoardTransition>,
    pub coverage: [Coverage; 4],
    pub final_stacks: [u64; 6],
    pub utilities: [i64; 6],
    pub action_count: u64,
    pub terminal_digest: String,
    pub settlement: rinnegan_game::Settlement,
}

/// The play seed and absolute deal index are independent simulation inputs.
/// Deal generation and Arena action draws are domain-separated streams.
pub fn play(
    policy: &Policy,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    seed: u64,
    deal_index: u64,
) -> Result<PlayReport, PolicyError> {
    let deck = Deck::shuffled(seed, deal_index);
    play_deal(policy, rules, model, deck.deal(), seed, deal_index)
}

/// Play caller-provided trusted physical cards, without a trainer or a
/// checkpoint. Action draws remain independent even for a fixed deck fixture.
pub fn play_deal(
    policy: &Policy,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    deal: Deal,
    seed: u64,
    deal_index: u64,
) -> Result<PlayReport, PolicyError> {
    policy.check_environment(rules, model)?;
    let limits = policy.limits();
    let mut cache = AssignmentCache::new(limits.cache_bytes)?;
    let context = HandContext::new(format!("play-{seed}-{deal_index}"), deal)?;
    let mut state = PublicState::with_context(rules, &context)?;
    let mut draws = Stream::new(seed, deal_index, StreamDomain::Arena);
    let mut actions = Vec::new();
    actions
        .try_reserve_exact(limits.max_path)
        .map_err(|_| PolicyError::Capacity)?;
    let mut board_transitions = Vec::new();
    board_transitions
        .try_reserve_exact(3)
        .map_err(|_| PolicyError::Capacity)?;
    let mut coverage =
        [Street::Preflop, Street::Flop, Street::Turn, Street::River].map(Coverage::new);
    let mut visited = 0_u64;
    let settlement = loop {
        visited = visited.checked_add(1).ok_or(PolicyError::Capacity)?;
        if visited > limits.max_nodes {
            return Err(PolicyError::Capacity);
        }
        match state.snapshot().phase.clone() {
            Phase::Betting { actor } => {
                if actions
                    .len()
                    .checked_add(board_transitions.len())
                    .ok_or(PolicyError::Capacity)?
                    >= limits.max_path
                {
                    return Err(PolicyError::Capacity);
                }
                let street = state.snapshot().street;
                let before = state_digest(state.snapshot());
                let lookup = policy.lookup(&state, &context, rules, model, &mut cache)?;
                coverage[street_index(street)].observe(lookup.category)?;
                let (ordinal, draw_unit53) = if lookup.category == LookupCategory::Forced {
                    (0_usize, None)
                } else {
                    // Stored f32 probabilities can have rounding residue.
                    // Normalize in fixed order as f64 only at the sampler boundary.
                    let sum: f64 = lookup.probabilities.iter().map(|&p| f64::from(p)).sum();
                    let normalized: Vec<_> = lookup
                        .probabilities
                        .iter()
                        .map(|&p| f64::from(p) / sum)
                        .collect();
                    let unit53 = draws.next_u64() >> 11;
                    let uniform = unit53 as f64 * (1.0 / 9_007_199_254_740_992.0);
                    (choose_weighted(&normalized, uniform)?, Some(unit53))
                };
                let chosen = *lookup
                    .actions
                    .get(ordinal)
                    .ok_or(PolicyError::Invalid("sampled ordinal"))?;
                let ordinal = u8::try_from(ordinal).map_err(|_| PolicyError::Capacity)?;
                if observed_ordinal(&state, chosen)? != ordinal {
                    return Err(PolicyError::Incompatible("sampled action ordering"));
                }
                let event_index = state.snapshot().history.len();
                state = apply(&state, actor, chosen)?;
                let transfer = match state.snapshot().history.get(event_index) {
                    Some(PublicEvent::Action(event))
                        if event.actor == actor && event.action == chosen =>
                    {
                        event.transfer.get()
                    }
                    _ => return Err(PolicyError::Invalid("applied action missing from history")),
                };
                actions.push(ActionTrace {
                    street,
                    actor,
                    before,
                    lookup,
                    ordinal,
                    draw_unit53,
                    chosen,
                    transfer,
                    after: state_digest(state.snapshot()),
                });
            }
            Phase::Chance { next_street } => {
                if board_transitions.len() == 3 {
                    return Err(PolicyError::Invalid("too many public reveals"));
                }
                state = reveal_next(&state, &context)?;
                board_transitions.push(BoardTransition {
                    street: next_street,
                    board: state.snapshot().board.clone(),
                    after: state_digest(state.snapshot()),
                });
            }
            Phase::Showdown => state = settle(&state, &context)?,
            Phase::Terminal { settlement } => break *settlement,
        }
    };
    for row in &mut coverage {
        row.finish()?;
    }
    let final_stacks = settlement.final_stacks.map(|n| n.get());
    let utilities = settlement.utilities;
    let total = final_stacks
        .into_iter()
        .try_fold(0_u64, |sum, chips| sum.checked_add(chips))
        .ok_or(PolicyError::Capacity)?;
    let net = utilities
        .into_iter()
        .try_fold(0_i64, |sum, chips| sum.checked_add(chips))
        .ok_or(PolicyError::Capacity)?;
    if total != 60_000 || net != 0 || state.snapshot().stacks.map(|n| n.get()) != final_stacks {
        return Err(PolicyError::Invalid("terminal chip conservation"));
    }
    let action_count = u64::try_from(actions.len()).map_err(|_| PolicyError::Capacity)?;
    Ok(PlayReport {
        policy_id: policy.policy_id(),
        street_policy_ids: policy.street_policy_ids(),
        policy_digest: policy.policy_digest().to_owned(),
        source_boundary: policy.source_boundary(),
        seed,
        deal_index,
        actions,
        board_transitions,
        coverage,
        final_stacks,
        utilities,
        action_count,
        terminal_digest: state_digest(state.snapshot()),
        settlement,
    })
}

/// One independent duplicate-deal block. Each focal seat plays against the
/// same frozen opponent policy on the same physical deck, in Seat::ORDER.
#[derive(Debug, Serialize)]
pub struct FrozenLineupBlock {
    pub block: u64,
    pub deck_digest: String,
    pub focal_utilities: [i64; 6],
    pub focal_coverage: [Coverage; 4],
    pub opponent_coverage: [Coverage; 4],
}

#[derive(Debug, Serialize)]
pub struct FrozenLineupVisit<'a> {
    pub block: u64,
    pub focal_seat: Seat,
    pub actor: Seat,
    pub street: Street,
    pub lookup: &'a Lookup,
    pub ordinal: usize,
    pub actor_draw: u64,
}

/// Run one arm at a time. The caller provides a bounded analysis cache grant
/// and streams block records to its receipt, without retaining hand traces.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_frozen_lineup(
    focal: &IndexedPolicy,
    opponents: &IndexedPolicy,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    seed: u64,
    first_block: u64,
    blocks: u64,
    cache_bytes: usize,
    emit: impl FnMut(&FrozenLineupBlock) -> Result<(), PolicyError>,
) -> Result<(), PolicyError> {
    evaluate_frozen_lineup_with_visits(
        focal,
        opponents,
        rules,
        model,
        seed,
        first_block,
        blocks,
        cache_bytes,
        emit,
        |_| Ok(()),
    )
}

/// Independent fixed-policy probe/evaluation with optional streamed decision
/// observations. Visit weights are collected on a frozen reference arm.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_frozen_lineup_with_visits(
    focal: &IndexedPolicy,
    opponents: &IndexedPolicy,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    seed: u64,
    first_block: u64,
    blocks: u64,
    cache_bytes: usize,
    mut emit: impl FnMut(&FrozenLineupBlock) -> Result<(), PolicyError>,
    mut visit: impl FnMut(&FrozenLineupVisit<'_>) -> Result<(), PolicyError>,
) -> Result<(), PolicyError> {
    focal.check_environment(rules, model)?;
    opponents.check_environment(rules, model)?;
    let end = first_block
        .checked_add(blocks)
        .ok_or(PolicyError::Capacity)?;
    if blocks != 0
        && (end - 1)
            .checked_mul(6)
            .and_then(|n| n.checked_add(5))
            .is_none()
    {
        return Err(PolicyError::Capacity);
    }
    let mut cache = AssignmentCache::new(cache_bytes)?;
    let max_nodes = focal.limits().max_nodes.min(opponents.limits().max_nodes);
    for block in first_block..end {
        let deck = Deck::shuffled(seed, block);
        let mut receipt = FrozenLineupBlock {
            block,
            deck_digest: blake3::hash(&deck.ids()).to_hex().to_string(),
            focal_utilities: [0; 6],
            focal_coverage: [Street::Preflop, Street::Flop, Street::Turn, Street::River]
                .map(Coverage::new),
            opponent_coverage: [Street::Preflop, Street::Flop, Street::Turn, Street::River]
                .map(Coverage::new),
        };
        // Restart each physical seat's draw stream independently on every
        // rotation. A divergent number of actions by one seat cannot shift
        // the random stream of another seat.
        let stream_base = block.checked_mul(6).ok_or(PolicyError::Capacity)?;
        for focal_seat in Seat::ORDER {
            cache.clear_deal();
            let context = HandContext::new(format!("frozen-{seed}-{block}"), deck.deal())?;
            let mut state = PublicState::with_context(rules, &context)?;
            let mut streams: [Stream; 6] = std::array::from_fn(|seat| {
                Stream::new(seed, stream_base + seat as u64, StreamDomain::Arena)
            });
            let mut nodes = 0u64;
            let mut actor_draws = [0u64; 6];
            let settlement = loop {
                nodes = nodes.checked_add(1).ok_or(PolicyError::Capacity)?;
                if nodes > max_nodes {
                    return Err(PolicyError::Capacity);
                }
                match state.snapshot().phase.clone() {
                    Phase::Betting { actor } => {
                        let policy = if actor == focal_seat {
                            focal
                        } else {
                            opponents
                        };
                        let lookup = policy.lookup(&state, &context, rules, model, &mut cache)?;
                        let coverage = if actor == focal_seat {
                            &mut receipt.focal_coverage
                        } else {
                            &mut receipt.opponent_coverage
                        };
                        coverage[street_index(state.snapshot().street)].observe(lookup.category)?;
                        let ordinal = if lookup.category == LookupCategory::Forced {
                            0
                        } else {
                            let mass: f64 =
                                lookup.probabilities.iter().map(|&p| f64::from(p)).sum();
                            let normalized: Vec<_> = lookup
                                .probabilities
                                .iter()
                                .map(|&p| f64::from(p) / mass)
                                .collect();
                            let unit53 = streams[actor.index()].next_u64() >> 11;
                            choose_weighted(
                                &normalized,
                                unit53 as f64 * (1.0 / 9_007_199_254_740_992.0),
                            )?
                        };
                        if lookup.category != LookupCategory::Forced {
                            actor_draws[actor.index()] += 1;
                        }
                        visit(&FrozenLineupVisit {
                            block,
                            focal_seat,
                            actor,
                            street: state.snapshot().street,
                            lookup: &lookup,
                            ordinal,
                            actor_draw: actor_draws[actor.index()],
                        })?;
                        let action = *lookup
                            .actions
                            .get(ordinal)
                            .ok_or(PolicyError::Invalid("sampled ordinal"))?;
                        if usize::from(observed_ordinal(&state, action)?) != ordinal {
                            return Err(PolicyError::Incompatible("sampled action ordering"));
                        }
                        state = apply(&state, actor, action)?;
                    }
                    Phase::Chance { .. } => state = reveal_next(&state, &context)?,
                    Phase::Showdown => state = settle(&state, &context)?,
                    Phase::Terminal { settlement } => break *settlement,
                }
            };
            let final_stacks = settlement.final_stacks.map(|n| n.get());
            if final_stacks.into_iter().sum::<u64>() != 60_000
                || settlement.utilities.into_iter().sum::<i64>() != 0
                || state.snapshot().stacks.map(|n| n.get()) != final_stacks
            {
                return Err(PolicyError::Invalid("terminal chip conservation"));
            }
            receipt.focal_utilities[focal_seat.index()] = settlement.utilities[focal_seat.index()];
        }
        for coverage in receipt
            .focal_coverage
            .iter_mut()
            .chain(&mut receipt.opponent_coverage)
        {
            coverage.finish()?;
        }
        emit(&receipt)?;
    }
    Ok(())
}
