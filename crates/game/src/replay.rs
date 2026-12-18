use rinnegan_cards::CHANCE_IDENTITY;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    Action, ActionError, ActionEvent, Chips, HandContext, Phase, PublicEvent, PublicState,
    RulesFingerprint, SEAT_COUNT, Seat, Settlement, Snapshot, Street, ValidatedRules, apply,
    reveal_next, settle,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceHeader {
    pub schema: u32,
    pub rules: RulesFingerprint,
    pub seat_map: [Seat; SEAT_COUNT],
    pub deal_id: String,
    pub initial_stacks: [Chips; SEAT_COUNT],
    pub blind_postings: [Chips; SEAT_COUNT],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacySettlement {
    pub winner: Seat,
    pub refunds: [Chips; SEAT_COUNT],
    pub awards: [Chips; SEAT_COUNT],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LegacyPhase {
    Betting { actor: Seat },
    Terminal { settlement: LegacySettlement },
}

/// Schema-one wire representation. Never extend this with runtime fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacySnapshot {
    pub rules: RulesFingerprint,
    pub street: Street,
    pub phase: LegacyPhase,
    pub active: [bool; SEAT_COUNT],
    pub stacks: [Chips; SEAT_COUNT],
    pub commitments: [Chips; SEAT_COUNT],
    pub net_commitments: [Chips; SEAT_COUNT],
    pub pot: Chips,
    pub history: Vec<ActionEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceStep {
    pub event: ActionEvent,
    pub state_after: LegacySnapshot,
    pub state_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalkTrace {
    pub header: TraceHeader,
    pub initial_state: LegacySnapshot,
    pub initial_digest: String,
    pub steps: Vec<TraceStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandTraceHeader {
    pub schema: u32,
    pub rules: RulesFingerprint,
    pub seat_map: [Seat; SEAT_COUNT],
    pub deal_id: String,
    pub initial_stacks: [Chips; SEAT_COUNT],
    pub blind_postings: [Chips; SEAT_COUNT],
    pub chance: TraceChanceIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceChanceIdentity {
    pub generator: String,
    pub seed_derivation: String,
    pub card_encoding: String,
    pub shuffle: String,
    pub bounded_sampler: String,
    pub deal_order: String,
}

/// A transition can emit multiple events (the final fold and an immediate
/// uncontested award). They share the atomic successor. Event indices in
/// errors count individual events across these transition groups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandTraceStep {
    pub events: Vec<PublicEvent>,
    pub state_after: Snapshot,
    pub state_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandTrace {
    pub header: HandTraceHeader,
    pub initial_state: Snapshot,
    pub initial_digest: String,
    pub steps: Vec<HandTraceStep>,
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum ReplayError {
    #[error("invalid replay header field {0}")]
    Header(&'static str),
    #[error("failed to create initial state: {0}")]
    Initial(#[from] ActionError),
    #[error("initial state mismatch in {0}")]
    InitialMismatch(&'static str),
    #[error("event {index}: {source}")]
    Action {
        index: usize,
        #[source]
        source: ActionError,
    },
    #[error("event {index}: mismatch in {field}")]
    Mismatch { index: usize, field: &'static str },
    #[error("hand ended before settlement after {events} events")]
    Incomplete { events: usize },
}

impl TraceHeader {
    fn new(rules: &ValidatedRules, deal_id: String) -> Result<Self, ReplayError> {
        if deal_id.is_empty() {
            return Err(ReplayError::Header("deal_id"));
        }
        let mut blind_postings = [Chips::ZERO; SEAT_COUNT];
        blind_postings[Seat::Sb.index()] = Chips::new(rules.small_blind());
        blind_postings[Seat::Bb.index()] = Chips::new(rules.big_blind());
        Ok(Self {
            schema: 1,
            rules: rules.fingerprint(),
            seat_map: rules.seats(),
            deal_id,
            initial_stacks: [Chips::new(rules.stack_chips()); SEAT_COUNT],
            blind_postings,
        })
    }

    fn validate(&self, rules: &ValidatedRules) -> Result<(), ReplayError> {
        let expected = Self::new(rules, self.deal_id.clone())?;
        check_header(&[
            (self.schema == expected.schema, "schema"),
            (self.rules == expected.rules, "rules"),
            (self.seat_map == expected.seat_map, "seat_map"),
            (
                self.initial_stacks == expected.initial_stacks,
                "initial_stacks",
            ),
            (
                self.blind_postings == expected.blind_postings,
                "blind_postings",
            ),
        ])
    }
}

fn first_difference(fields: &[(bool, &'static str)]) -> Option<&'static str> {
    fields
        .iter()
        .find_map(|&(equal, field)| (!equal).then_some(field))
}

fn check_header(fields: &[(bool, &'static str)]) -> Result<(), ReplayError> {
    match first_difference(fields) {
        Some(field) => Err(ReplayError::Header(field)),
        None => Ok(()),
    }
}

impl HandTraceHeader {
    fn new(rules: &ValidatedRules, context: &HandContext) -> Result<Self, ReplayError> {
        let base = TraceHeader::new(rules, context.deal_id().to_owned())?;
        Ok(Self {
            schema: 2,
            rules: base.rules,
            seat_map: base.seat_map,
            deal_id: base.deal_id,
            initial_stacks: base.initial_stacks,
            blind_postings: base.blind_postings,
            chance: TraceChanceIdentity {
                generator: CHANCE_IDENTITY.generator.to_owned(),
                seed_derivation: CHANCE_IDENTITY.seed_derivation.to_owned(),
                card_encoding: CHANCE_IDENTITY.card_encoding.to_owned(),
                shuffle: CHANCE_IDENTITY.shuffle.to_owned(),
                bounded_sampler: CHANCE_IDENTITY.bounded_sampler.to_owned(),
                deal_order: CHANCE_IDENTITY.deal_order.to_owned(),
            },
        })
    }

    fn validate(&self, rules: &ValidatedRules, context: &HandContext) -> Result<(), ReplayError> {
        let expected = Self::new(rules, context)?;
        check_header(&[
            (self.schema == expected.schema, "schema"),
            (self.rules == expected.rules, "rules"),
            (self.deal_id == expected.deal_id, "deal_id"),
            (self.seat_map == expected.seat_map, "seat_map"),
            (
                self.initial_stacks == expected.initial_stacks,
                "initial_stacks",
            ),
            (
                self.blind_postings == expected.blind_postings,
                "blind_postings",
            ),
            (self.chance == expected.chance, "chance"),
        ])
    }
}

fn legacy_projection(snapshot: &Snapshot) -> Result<LegacySnapshot, ActionError> {
    if snapshot.street != Street::Preflop || !snapshot.board.is_empty() {
        return Err(ActionError::Invariant("schema-one walk has no board"));
    }
    let phase = match &snapshot.phase {
        Phase::Betting { actor } => LegacyPhase::Betting { actor: *actor },
        Phase::Terminal { settlement } => {
            let mut active = Seat::ORDER
                .into_iter()
                .filter(|seat| snapshot.active[seat.index()]);
            let winner = active
                .next()
                .ok_or(ActionError::Invariant("legacy winner missing"))?;
            if active.next().is_some() {
                return Err(ActionError::Invariant("legacy walk must be uncontested"));
            }
            LegacyPhase::Terminal {
                settlement: LegacySettlement {
                    winner,
                    refunds: settlement.refunds,
                    awards: settlement.awards,
                },
            }
        }
        _ => {
            return Err(ActionError::Invariant(
                "schema-one walk cannot reach chance or showdown",
            ));
        }
    };
    let mut history = Vec::new();
    for event in &snapshot.history {
        match event {
            PublicEvent::Action(action) if action.action == Action::Fold => {
                history.push(action.clone())
            }
            PublicEvent::Settlement { .. } if snapshot.phase.is_terminal() => {}
            _ => {
                return Err(ActionError::Invariant(
                    "schema-one trace only supports folds",
                ));
            }
        }
    }
    Ok(LegacySnapshot {
        rules: snapshot.rules,
        street: snapshot.street,
        phase,
        active: snapshot.active,
        stacks: snapshot.stacks,
        commitments: snapshot.commitments,
        net_commitments: snapshot.net_commitments,
        pot: snapshot.pot,
        history,
    })
}

fn legacy_step(
    before: &PublicState,
    actor: Seat,
    action: Action,
    index: usize,
) -> Result<(PublicState, TraceStep), ReplayError> {
    if action != Action::Fold {
        return Err(ReplayError::Mismatch {
            index,
            field: "action",
        });
    }
    let next =
        apply(before, actor, action).map_err(|source| ReplayError::Action { index, source })?;
    let actual = legacy_projection(next.snapshot())
        .map_err(|source| ReplayError::Action { index, source })?;
    let event = actual
        .history
        .last()
        .ok_or(ReplayError::Mismatch {
            index,
            field: "history",
        })?
        .clone();
    let step = TraceStep {
        event,
        state_digest: legacy_state_digest(&actual),
        state_after: actual,
    };
    Ok((next, step))
}

impl WalkTrace {
    pub fn record(
        rules: &ValidatedRules,
        deal_id: impl Into<String>,
        actions: impl IntoIterator<Item = (Seat, Action)>,
    ) -> Result<Self, ReplayError> {
        let header = TraceHeader::new(rules, deal_id.into())?;
        let mut state = PublicState::new(rules)?;
        let initial_state = legacy_projection(state.snapshot())?;
        let initial_digest = legacy_state_digest(&initial_state);
        let mut steps = Vec::new();
        for (index, (actor, action)) in actions.into_iter().enumerate() {
            let (next, step) = legacy_step(&state, actor, action, index)?;
            state = next;
            steps.push(step);
        }
        if !state.snapshot().phase.is_terminal() {
            return Err(ReplayError::Incomplete {
                events: steps.len(),
            });
        }
        Ok(Self {
            header,
            initial_state,
            initial_digest,
            steps,
        })
    }

    pub fn replay(&self, rules: &ValidatedRules) -> Result<Vec<PublicState>, ReplayError> {
        self.header.validate(rules)?;
        let mut state = PublicState::new(rules)?;
        let initial = legacy_projection(state.snapshot())?;
        if let Some(field) = legacy_difference(&initial, &self.initial_state) {
            return Err(ReplayError::InitialMismatch(field));
        }
        if legacy_state_digest(&initial) != self.initial_digest {
            return Err(ReplayError::InitialMismatch("state_digest"));
        }
        let mut states = vec![state.clone()];
        for (index, step) in self.steps.iter().enumerate() {
            let (next, actual) = legacy_step(&state, step.event.actor, step.event.action, index)?;
            if let Some(field) = action_difference(&actual.event, &step.event)
                .or_else(|| legacy_difference(&actual.state_after, &step.state_after))
            {
                return Err(ReplayError::Mismatch { index, field });
            }
            if actual.state_digest != step.state_digest {
                return Err(ReplayError::Mismatch {
                    index,
                    field: "state_digest",
                });
            }
            state = next;
            states.push(state.clone());
        }
        if !state.snapshot().phase.is_terminal() {
            return Err(ReplayError::Incomplete {
                events: self.steps.len(),
            });
        }
        Ok(states)
    }
}

fn transition_step(
    before: &PublicState,
    after: &PublicState,
    index: usize,
) -> Result<HandTraceStep, ReplayError> {
    let count = before.snapshot().history.len();
    let snapshot = after.snapshot();
    let events = snapshot.history.get(count..).ok_or(ReplayError::Mismatch {
        index,
        field: "history",
    })?;
    if events.is_empty() {
        return Err(ReplayError::Mismatch {
            index,
            field: "events",
        });
    }
    Ok(HandTraceStep {
        events: events.to_vec(),
        state_after: snapshot.clone(),
        state_digest: state_digest(snapshot),
    })
}

fn append_transition(
    state: &mut PublicState,
    next: PublicState,
    steps: &mut Vec<HandTraceStep>,
) -> Result<(), ReplayError> {
    let index = state.snapshot().history.len();
    steps.push(transition_step(state, &next, index)?);
    *state = next;
    Ok(())
}

fn advance_automatic(
    state: &mut PublicState,
    context: &HandContext,
    steps: &mut Vec<HandTraceStep>,
) -> Result<(), ReplayError> {
    loop {
        let index = state.snapshot().history.len();
        let next = match state.snapshot().phase {
            Phase::Chance { .. } => reveal_next(state, context),
            Phase::Showdown => settle(state, context),
            _ => return Ok(()),
        }
        .map_err(|source| ReplayError::Action { index, source })?;
        append_transition(state, next, steps)?;
    }
}

impl HandTrace {
    /// Record every accepted action and any forced chance/showdown transition.
    pub fn record(
        rules: &ValidatedRules,
        context: &HandContext,
        actions: impl IntoIterator<Item = (Seat, Action)>,
    ) -> Result<Self, ReplayError> {
        let header = HandTraceHeader::new(rules, context)?;
        let mut state = PublicState::with_context(rules, context)?;
        let initial_state = state.snapshot().clone();
        let initial_digest = state_digest(&initial_state);
        let mut steps = Vec::new();
        for (actor, action) in actions {
            advance_automatic(&mut state, context, &mut steps)?;
            let index = state.snapshot().history.len();
            let next = apply(&state, actor, action)
                .map_err(|source| ReplayError::Action { index, source })?;
            append_transition(&mut state, next, &mut steps)?;
        }
        advance_automatic(&mut state, context, &mut steps)?;
        if !state.snapshot().phase.is_terminal() {
            return Err(ReplayError::Incomplete {
                events: state.snapshot().history.len(),
            });
        }
        Ok(Self {
            header,
            initial_state,
            initial_digest,
            steps,
        })
    }

    pub fn replay(
        &self,
        rules: &ValidatedRules,
        context: &HandContext,
    ) -> Result<Vec<PublicState>, ReplayError> {
        self.header.validate(rules, context)?;
        let mut state = PublicState::with_context(rules, context)?;
        if let Some(field) = snapshot_difference(state.snapshot(), &self.initial_state) {
            return Err(ReplayError::InitialMismatch(field));
        }
        if state_digest(state.snapshot()) != self.initial_digest {
            return Err(ReplayError::InitialMismatch("state_digest"));
        }
        let mut states = vec![state.clone()];
        for step in &self.steps {
            let index = state.snapshot().history.len();
            let event = step.events.first().ok_or(ReplayError::Mismatch {
                index,
                field: "events",
            })?;
            let next = match event {
                PublicEvent::Action(event) => apply(&state, event.actor, event.action),
                PublicEvent::Reveal { .. } => reveal_next(&state, context),
                PublicEvent::Settlement { .. } => settle(&state, context),
            }
            .map_err(|source| ReplayError::Action { index, source })?;
            let actual = transition_step(&state, &next, index)?;
            for (offset, (expected, observed)) in step.events.iter().zip(&actual.events).enumerate()
            {
                if let Some(field) = event_difference(observed, expected) {
                    return Err(ReplayError::Mismatch {
                        index: index + offset,
                        field,
                    });
                }
            }
            if step.events.len() != actual.events.len() {
                return Err(ReplayError::Mismatch {
                    index: index + step.events.len().min(actual.events.len()),
                    field: "events",
                });
            }
            if let Some(field) = snapshot_difference(&actual.state_after, &step.state_after) {
                return Err(ReplayError::Mismatch { index, field });
            }
            if actual.state_digest != step.state_digest {
                return Err(ReplayError::Mismatch {
                    index,
                    field: "state_digest",
                });
            }
            state = next;
            states.push(state.clone());
        }
        if !state.snapshot().phase.is_terminal() {
            return Err(ReplayError::Incomplete {
                events: state.snapshot().history.len(),
            });
        }
        Ok(states)
    }
}

fn action_difference(actual: &ActionEvent, expected: &ActionEvent) -> Option<&'static str> {
    first_difference(&[
        (actual.sequence == expected.sequence, "sequence"),
        (actual.street == expected.street, "event.street"),
        (actual.actor == expected.actor, "event.actor"),
        (actual.action == expected.action, "action"),
        (
            actual.total_after_action == expected.total_after_action,
            "total_after_action",
        ),
        (actual.transfer == expected.transfer, "transfer"),
    ])
}

fn event_difference(actual: &PublicEvent, expected: &PublicEvent) -> Option<&'static str> {
    match (actual, expected) {
        (PublicEvent::Action(actual), PublicEvent::Action(expected)) => {
            action_difference(actual, expected)
        }
        (
            PublicEvent::Reveal {
                sequence,
                street,
                board,
            },
            PublicEvent::Reveal {
                sequence: s,
                street: t,
                board: b,
            },
        ) => first_difference(&[
            (sequence == s, "sequence"),
            (street == t, "event.street"),
            (board == b, "board"),
        ]),
        (
            PublicEvent::Settlement {
                sequence,
                settlement,
            },
            PublicEvent::Settlement {
                sequence: s,
                settlement: p,
            },
        ) => first_difference(&[(sequence == s, "sequence"), (settlement == p, "settlement")]),
        _ => Some("event.kind"),
    }
}

fn legacy_difference(actual: &LegacySnapshot, expected: &LegacySnapshot) -> Option<&'static str> {
    first_difference(&[
        (actual.rules == expected.rules, "state.rules"),
        (actual.street == expected.street, "state.street"),
        (actual.phase == expected.phase, "phase"),
        (actual.active == expected.active, "active"),
        (actual.commitments == expected.commitments, "commitments"),
        (
            actual.net_commitments == expected.net_commitments,
            "net_commitments",
        ),
        (actual.pot == expected.pot, "pot"),
        (actual.stacks == expected.stacks, "stacks"),
        (actual.history == expected.history, "history"),
    ])
}

fn snapshot_difference(actual: &Snapshot, expected: &Snapshot) -> Option<&'static str> {
    first_difference(&[
        (actual.rules == expected.rules, "state.rules"),
        (actual.street == expected.street, "state.street"),
        (actual.phase.actor() == expected.phase.actor(), "actor"),
        (actual.phase == expected.phase, "phase"),
        (actual.active == expected.active, "active"),
        (actual.commitments == expected.commitments, "commitments"),
        (
            actual.net_commitments == expected.net_commitments,
            "net_commitments",
        ),
        (actual.pot == expected.pot, "pot"),
        (actual.stacks == expected.stacks, "stacks"),
        (actual.board == expected.board, "board"),
        (actual.street_paid == expected.street_paid, "street_paid"),
        (actual.price == expected.price, "price"),
        (
            actual.last_full_increment == expected.last_full_increment,
            "last_full_increment",
        ),
        (actual.pending == expected.pending, "pending"),
        (
            actual.last_acted_price == expected.last_acted_price,
            "last_acted_price",
        ),
        (actual.history == expected.history, "history"),
    ])
}

fn legacy_state_digest(snapshot: &LegacySnapshot) -> String {
    let mut digest = blake3::Hasher::new();
    digest.update(b"rinnegan-public-state-v1\0");
    digest.update(snapshot.rules.as_bytes());
    digest.update(&[street_code(snapshot.street)]);
    match &snapshot.phase {
        LegacyPhase::Betting { actor } => {
            digest.update(&[0, actor.index() as u8]);
        }
        LegacyPhase::Terminal { settlement } => {
            digest.update(&[1, settlement.winner.index() as u8]);
            encode_chips(&mut digest, &settlement.refunds);
            encode_chips(&mut digest, &settlement.awards);
        }
    }
    digest.update(&snapshot.active.map(u8::from));
    encode_chips(&mut digest, &snapshot.stacks);
    encode_chips(&mut digest, &snapshot.commitments);
    encode_chips(&mut digest, &snapshot.net_commitments);
    encode_chips(&mut digest, &[snapshot.pot]);
    digest.update(&(snapshot.history.len() as u64).to_le_bytes());
    for event in &snapshot.history {
        encode_action(&mut digest, event);
    }
    digest.finalize().to_hex().to_string()
}

/// Schema-two public state digest, with explicit event and phase discriminants.
/// Fixed-width integer fields and sequence lengths use little endian.
/// The private hand context is never part of a public snapshot digest.
pub fn state_digest(snapshot: &Snapshot) -> String {
    let mut digest = blake3::Hasher::new();
    digest.update(b"rinnegan-public-state-v2\0");
    digest.update(snapshot.rules.as_bytes());
    digest.update(&[street_code(snapshot.street)]);
    match &snapshot.phase {
        Phase::Betting { actor } => {
            digest.update(&[0, actor.index() as u8]);
        }
        Phase::Chance { next_street } => {
            digest.update(&[1, street_code(*next_street)]);
        }
        Phase::Showdown => {
            digest.update(&[2]);
        }
        Phase::Terminal { settlement } => {
            digest.update(&[3]);
            encode_settlement(&mut digest, settlement);
        }
    }
    digest.update(&snapshot.active.map(u8::from));
    encode_chips(&mut digest, &snapshot.stacks);
    encode_chips(&mut digest, &snapshot.commitments);
    encode_chips(&mut digest, &snapshot.net_commitments);
    encode_chips(&mut digest, &[snapshot.pot]);
    encode_cards(&mut digest, &snapshot.board);
    encode_chips(&mut digest, &snapshot.street_paid);
    encode_chips(&mut digest, &[snapshot.price, snapshot.last_full_increment]);
    digest.update(&snapshot.pending.map(u8::from));
    for faced in snapshot.last_acted_price {
        match faced {
            Some(price) => {
                digest.update(&[1]);
                encode_chips(&mut digest, &[price]);
            }
            None => {
                digest.update(&[0]);
            }
        }
    }
    digest.update(&(snapshot.history.len() as u64).to_le_bytes());
    for event in &snapshot.history {
        match event {
            PublicEvent::Action(event) => {
                digest.update(&[0]);
                encode_action(&mut digest, event);
            }
            PublicEvent::Reveal {
                sequence,
                street,
                board,
            } => {
                digest.update(&[1]);
                digest.update(&sequence.to_le_bytes());
                digest.update(&[street_code(*street)]);
                encode_cards(&mut digest, board);
            }
            PublicEvent::Settlement {
                sequence,
                settlement,
            } => {
                digest.update(&[2]);
                digest.update(&sequence.to_le_bytes());
                encode_settlement(&mut digest, settlement);
            }
        }
    }
    digest.finalize().to_hex().to_string()
}

fn encode_action(digest: &mut blake3::Hasher, event: &ActionEvent) {
    digest.update(&event.sequence.to_le_bytes());
    digest.update(&[street_code(event.street), event.actor.index() as u8]);
    match event.action {
        Action::Fold => digest.update(&[0]),
        Action::Check => digest.update(&[1]),
        Action::Call => digest.update(&[2]),
        Action::RaiseTo(amount) => {
            digest.update(&[3]);
            digest.update(&amount.get().to_le_bytes())
        }
    };
    encode_chips(digest, &[event.total_after_action, event.transfer]);
}

fn encode_settlement(digest: &mut blake3::Hasher, settlement: &Settlement) {
    encode_chips(digest, &settlement.original_commitments);
    encode_chips(digest, &settlement.net_commitments);
    encode_chips(digest, &settlement.refunds);
    encode_chips(digest, &settlement.awards);
    encode_chips(digest, &settlement.final_stacks);
    for utility in settlement.utilities {
        digest.update(&utility.to_le_bytes());
    }
    digest.update(&(settlement.tiers.len() as u64).to_le_bytes());
    for tier in &settlement.tiers {
        encode_chips(digest, &[tier.lower, tier.upper, tier.amount]);
        digest.update(&tier.contributors.map(u8::from));
        digest.update(&tier.eligible.map(u8::from));
        digest.update(&tier.winners.map(u8::from));
        encode_chips(digest, &tier.awards);
    }
}

fn encode_cards(digest: &mut blake3::Hasher, cards: &[rinnegan_cards::Card]) {
    digest.update(&(cards.len() as u64).to_le_bytes());
    for card in cards {
        digest.update(&[card.id()]);
    }
}

fn encode_chips(digest: &mut blake3::Hasher, amounts: &[Chips]) {
    for amount in amounts {
        digest.update(&amount.get().to_le_bytes());
    }
}

const fn street_code(street: Street) -> u8 {
    match street {
        Street::Preflop => 0,
        Street::Flop => 1,
        Street::Turn => 2,
        Street::River => 3,
    }
}
