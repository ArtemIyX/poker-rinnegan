use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::settle::{sum_chips, uncontested};
use crate::{Chips, RulesFingerprint, SEAT_COUNT, Seat, Settlement, ValidatedRules};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Street {
    Preflop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Fold,
    Check,
    Call,
    RaiseTo(Chips),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Phase {
    Betting { actor: Seat },
    Terminal { settlement: Settlement },
}

impl Phase {
    pub const fn actor(&self) -> Option<Seat> {
        match self {
            Self::Betting { actor } => Some(*actor),
            Self::Terminal { .. } => None,
        }
    }
}

/// A normalized action, with its recomputed payment, before settlement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicEvent {
    pub sequence: u32,
    pub street: Street,
    pub actor: Seat,
    pub action: Action,
    pub total_after_action: Chips,
    pub transfer: Chips,
}

/// Serializable observation of the complete public state of the walk preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub rules: RulesFingerprint,
    pub street: Street,
    pub phase: Phase,
    pub active: [bool; SEAT_COUNT],
    pub stacks: [Chips; SEAT_COUNT],
    /// Original payments, retained after settlement for the audit trail.
    pub commitments: [Chips; SEAT_COUNT],
    /// Original payments less unmatched refunds, including after settlement.
    pub net_commitments: [Chips; SEAT_COUNT],
    /// Net committed chips which have yet to be distributed.
    pub pot: Chips,
    pub history: Vec<PublicEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicState {
    initial_stacks: [Chips; SEAT_COUNT],
    snapshot: Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ActionError {
    #[error("expected actor {expected}, got {actual}")]
    WrongActor { expected: Seat, actual: Seat },
    #[error("hand already settled")]
    Terminal,
    #[error("the walk preview does not implement action {0:?}")]
    UnsupportedAction(Action),
    #[error("chip or sequence arithmetic overflow or underflow")]
    Arithmetic,
    #[error("state invariant failed: {0}")]
    Invariant(&'static str),
}

impl PublicState {
    pub fn new(rules: &ValidatedRules) -> Result<Self, ActionError> {
        let initial_stacks = [Chips::new(rules.stack_chips()); SEAT_COUNT];
        let mut stacks = initial_stacks;
        let mut commitments = [Chips::ZERO; SEAT_COUNT];

        for (seat, blind) in [
            (Seat::Sb, rules.small_blind()),
            (Seat::Bb, rules.big_blind()),
        ] {
            let index = seat.index();
            let blind = Chips::new(blind);
            stacks[index] = stacks[index]
                .checked_sub(blind)
                .ok_or(ActionError::Arithmetic)?;
            commitments[index] = blind;
        }

        let state = Self {
            initial_stacks,
            snapshot: Snapshot {
                rules: rules.fingerprint(),
                street: Street::Preflop,
                phase: Phase::Betting { actor: Seat::Utg },
                active: [true; SEAT_COUNT],
                stacks,
                commitments,
                net_commitments: commitments,
                pot: sum_chips(&commitments)?,
                history: Vec::new(),
            },
        };
        state.check_accounting()?;
        Ok(state)
    }

    pub const fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn utilities(&self) -> Result<Option<[i64; SEAT_COUNT]>, ActionError> {
        if self.snapshot.phase.actor().is_some() {
            return Ok(None);
        }

        let mut utilities = [0; SEAT_COUNT];
        for (index, utility) in utilities.iter_mut().enumerate() {
            let final_stack = i64::try_from(self.snapshot.stacks[index].get())
                .map_err(|_| ActionError::Arithmetic)?;
            let initial_stack = i64::try_from(self.initial_stacks[index].get())
                .map_err(|_| ActionError::Arithmetic)?;
            *utility = final_stack
                .checked_sub(initial_stack)
                .ok_or(ActionError::Arithmetic)?;
        }

        Ok(Some(utilities))
    }

    fn check_accounting(&self) -> Result<(), ActionError> {
        let snapshot = &self.snapshot;
        let stack_total = sum_chips(&snapshot.stacks)?;
        let initial_total = sum_chips(&self.initial_stacks)?;
        if stack_total.checked_add(snapshot.pot) != Some(initial_total) {
            return Err(ActionError::Invariant("chips are not conserved"));
        }

        let net_total = sum_chips(&snapshot.net_commitments)?;
        match &snapshot.phase {
            Phase::Betting { .. } => {
                if snapshot.pot != net_total {
                    return Err(ActionError::Invariant("pot disagrees with commitments"));
                }
                for index in 0..SEAT_COUNT {
                    if snapshot.stacks[index].checked_add(snapshot.net_commitments[index])
                        != Some(self.initial_stacks[index])
                    {
                        return Err(ActionError::Invariant("seat chips are not conserved"));
                    }
                }
            }
            Phase::Terminal { settlement } => {
                if snapshot.pot != Chips::ZERO || sum_chips(&settlement.awards)? != net_total {
                    return Err(ActionError::Invariant("unsettled or misallocated pot"));
                }
                for index in 0..SEAT_COUNT {
                    if snapshot.net_commitments[index].checked_add(settlement.refunds[index])
                        != Some(snapshot.commitments[index])
                        || snapshot.stacks[index].checked_add(snapshot.net_commitments[index])
                            != self.initial_stacks[index].checked_add(settlement.awards[index])
                    {
                        return Err(ActionError::Invariant("settlement ledger does not balance"));
                    }
                }
            }
        }

        Ok(())
    }
}

/// Reference transition for the fold-only milestone walk. The caller retains
/// the original state unchanged on both a successful transition and an error.
pub fn apply(
    before: &PublicState,
    actor: Seat,
    action: Action,
) -> Result<PublicState, ActionError> {
    let expected = before.snapshot.phase.actor().ok_or(ActionError::Terminal)?;
    if actor != expected {
        return Err(ActionError::WrongActor {
            expected,
            actual: actor,
        });
    }
    if action != Action::Fold {
        return Err(ActionError::UnsupportedAction(action));
    }

    let mut next = before.clone();
    let snapshot = &mut next.snapshot;
    snapshot.active[actor.index()] = false;
    snapshot.history.push(PublicEvent {
        sequence: u32::try_from(snapshot.history.len()).map_err(|_| ActionError::Arithmetic)?,
        street: snapshot.street,
        actor,
        action,
        total_after_action: snapshot.commitments[actor.index()],
        transfer: Chips::ZERO,
    });

    let mut active = Seat::ORDER
        .into_iter()
        .filter(|seat| snapshot.active[seat.index()]);
    let first = active
        .next()
        .ok_or(ActionError::Invariant("no live seat"))?;
    if active.next().is_none() {
        let settlement = uncontested(first, &mut snapshot.stacks, &mut snapshot.net_commitments)?;
        snapshot.phase = Phase::Terminal { settlement };
        snapshot.pot = Chips::ZERO;
    } else {
        let next_actor = (1..=SEAT_COUNT)
            .map(|offset| Seat::ORDER[(actor.index() + offset) % SEAT_COUNT])
            .find(|seat| snapshot.active[seat.index()])
            .ok_or(ActionError::Invariant("no next actor"))?;
        snapshot.phase = Phase::Betting { actor: next_actor };
    }

    next.check_accounting()?;
    Ok(next)
}
