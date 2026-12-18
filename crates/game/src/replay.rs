use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    Action, ActionError, Chips, Phase, PublicEvent, PublicState, RulesFingerprint, SEAT_COUNT,
    Seat, Snapshot, Street, ValidatedRules, apply,
};

const TRACE_SCHEMA: u32 = 1;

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
pub struct TraceStep {
    pub event: PublicEvent,
    pub state_after: Snapshot,
    pub state_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalkTrace {
    pub header: TraceHeader,
    pub initial_state: Snapshot,
    pub initial_digest: String,
    pub steps: Vec<TraceStep>,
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
    #[error("walk ended before settlement after {events} events")]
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
            schema: TRACE_SCHEMA,
            rules: rules.fingerprint(),
            seat_map: rules.seats(),
            deal_id,
            initial_stacks: [Chips::new(rules.stack_chips()); SEAT_COUNT],
            blind_postings,
        })
    }

    fn validate(&self, rules: &ValidatedRules) -> Result<(), ReplayError> {
        let expected = Self::new(rules, self.deal_id.clone())?;
        for (matches, field) in [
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
        ] {
            if !matches {
                return Err(ReplayError::Header(field));
            }
        }
        Ok(())
    }
}

impl WalkTrace {
    pub fn record(
        rules: &ValidatedRules,
        deal_id: impl Into<String>,
        actions: impl IntoIterator<Item = (Seat, Action)>,
    ) -> Result<Self, ReplayError> {
        let header = TraceHeader::new(rules, deal_id.into())?;
        let mut state = PublicState::new(rules)?;
        let initial_state = state.snapshot().clone();
        let initial_digest = state_digest(&initial_state);
        let mut steps = Vec::new();

        for (index, (actor, action)) in actions.into_iter().enumerate() {
            state = apply(&state, actor, action)
                .map_err(|source| ReplayError::Action { index, source })?;
            let actual = state.snapshot();
            steps.push(TraceStep {
                event: last_event(actual, index)?.clone(),
                state_digest: state_digest(actual),
                state_after: actual.clone(),
            });
        }

        if state.snapshot().phase.actor().is_some() {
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

    /// Recompute genesis and every action. All recorded fields are treated
    /// solely as expectations. The returned states include genesis.
    pub fn replay(&self, rules: &ValidatedRules) -> Result<Vec<PublicState>, ReplayError> {
        self.header.validate(rules)?;
        let initial = PublicState::new(rules)?;
        if let Some(field) = snapshot_difference(initial.snapshot(), &self.initial_state) {
            return Err(ReplayError::InitialMismatch(field));
        }
        if state_digest(initial.snapshot()) != self.initial_digest {
            return Err(ReplayError::InitialMismatch("state_digest"));
        }
        let mut states = vec![initial];

        for (index, step) in self.steps.iter().enumerate() {
            let previous = states
                .last()
                .ok_or(ReplayError::Initial(ActionError::Invariant(
                    "missing genesis",
                )))?;
            let next = apply(previous, step.event.actor, step.event.action)
                .map_err(|source| ReplayError::Action { index, source })?;
            let actual = next.snapshot();
            if let Some(field) = event_difference(last_event(actual, index)?, &step.event) {
                return Err(ReplayError::Mismatch { index, field });
            }
            if let Some(field) = snapshot_difference(actual, &step.state_after) {
                return Err(ReplayError::Mismatch { index, field });
            }
            if state_digest(actual) != step.state_digest {
                return Err(ReplayError::Mismatch {
                    index,
                    field: "state_digest",
                });
            }

            states.push(next);
        }
        if states
            .last()
            .and_then(|state| state.snapshot().phase.actor())
            .is_some()
        {
            return Err(ReplayError::Incomplete {
                events: self.steps.len(),
            });
        }

        Ok(states)
    }
}

fn last_event(snapshot: &Snapshot, index: usize) -> Result<&PublicEvent, ReplayError> {
    snapshot.history.last().ok_or(ReplayError::Action {
        index,
        source: ActionError::Invariant("successful action missing from history"),
    })
}

fn event_difference(actual: &PublicEvent, expected: &PublicEvent) -> Option<&'static str> {
    [
        (actual.sequence == expected.sequence, "sequence"),
        (actual.street == expected.street, "event.street"),
        (actual.actor == expected.actor, "event.actor"),
        (actual.action == expected.action, "action"),
        (
            actual.total_after_action == expected.total_after_action,
            "total_after_action",
        ),
        (actual.transfer == expected.transfer, "transfer"),
    ]
    .into_iter()
    .find_map(|(matches, field)| (!matches).then_some(field))
}

fn snapshot_difference(actual: &Snapshot, expected: &Snapshot) -> Option<&'static str> {
    [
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
        (actual.history == expected.history, "history"),
    ]
    .into_iter()
    .find_map(|(matches, field)| (!matches).then_some(field))
}

/// Versioned digest of the public snapshot. Fixed-width integers use little
/// endian, enums use explicit discriminants, and history has a length prefix.
pub fn state_digest(snapshot: &Snapshot) -> String {
    let mut digest = blake3::Hasher::new();
    digest.update(b"rinnegan-public-state-v1\0");
    digest.update(snapshot.rules.as_bytes());
    digest.update(&[street_code(snapshot.street)]);
    match &snapshot.phase {
        Phase::Betting { actor } => {
            digest.update(&[0, actor.index() as u8]);
        }
        Phase::Terminal { settlement } => {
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
        encode_chips(&mut digest, &[event.total_after_action, event.transfer]);
    }
    digest.finalize().to_hex().to_string()
}

fn encode_chips(digest: &mut blake3::Hasher, amounts: &[Chips]) {
    for amount in amounts {
        digest.update(&amount.get().to_le_bytes());
    }
}

const fn street_code(street: Street) -> u8 {
    match street {
        Street::Preflop => 0,
    }
}
