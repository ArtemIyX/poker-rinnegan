use crate::{
    Action, ActionError, ActionEvent, Chips, LegalActions, Phase, PublicEvent, PublicState,
    SEAT_COUNT, Seat, Snapshot,
};

/// Query the same legality constraints enforced by the transition.
pub fn legal_actions(before: &PublicState, actor: Seat) -> Result<LegalActions, ActionError> {
    describe(before.snapshot(), actor)
}

fn describe(snapshot: &Snapshot, actor: Seat) -> Result<LegalActions, ActionError> {
    let expected = match snapshot.phase {
        Phase::Betting { actor } => actor,
        Phase::Terminal { .. } => return Err(ActionError::Terminal),
        _ => return Err(ActionError::WrongPhase),
    };
    if actor != expected {
        return Err(ActionError::WrongActor {
            expected,
            actual: actor,
        });
    }

    let index = actor.index();
    if !snapshot.active[index] || snapshot.stacks[index] == Chips::ZERO || !snapshot.pending[index]
    {
        return Err(ActionError::Invariant(
            "actor is not actionable and pending",
        ));
    }
    let paid = snapshot.street_paid[index];
    let stack = snapshot.stacks[index];
    let owed = snapshot
        .price
        .checked_sub(paid)
        .ok_or(ActionError::Arithmetic)?;
    let min_full = snapshot
        .price
        .checked_add(snapshot.last_full_increment)
        .ok_or(ActionError::Arithmetic)?;
    let max = paid.checked_add(stack).ok_or(ActionError::Arithmetic)?;

    let reopen = match snapshot.last_acted_price[index] {
        None => true,
        Some(last_price) => {
            snapshot
                .price
                .checked_sub(last_price)
                .ok_or(ActionError::Arithmetic)?
                >= snapshot.last_full_increment
        }
    };
    let opponent_can_respond = (0..SEAT_COUNT).any(|other| {
        other != index && snapshot.active[other] && snapshot.stacks[other] > Chips::ZERO
    });
    let can_raise = reopen && opponent_can_respond && max > snapshot.price;

    Ok(LegalActions {
        can_fold: owed > Chips::ZERO,
        can_check: owed == Chips::ZERO,
        can_call: owed > Chips::ZERO,
        call_amount: owed.min(stack),
        min_full_raise_to: min_full,
        max_raise_to: max,
        can_raise,
        can_short_all_in: can_raise && max < min_full,
        reopen,
    })
}

/// Update the owned successor snapshot only after validating its action.
/// The lifecycle layer decides the next phase and actor after this street update.
pub(crate) fn apply_action(
    snapshot: &mut Snapshot,
    actor: Seat,
    action: Action,
) -> Result<(), ActionError> {
    let legal = describe(snapshot, actor)?;
    if !legal.contains(action) {
        return Err(ActionError::IllegalAction {
            action,
            reason: "outside the exact legal action set",
        });
    }

    let index = actor.index();
    let transfer = match action {
        Action::Fold | Action::Check => Chips::ZERO,
        Action::Call => legal.call_amount,
        Action::RaiseTo(total) => total
            .checked_sub(snapshot.street_paid[index])
            .ok_or(ActionError::Arithmetic)?,
    };
    let stack = snapshot.stacks[index]
        .checked_sub(transfer)
        .ok_or(ActionError::Arithmetic)?;
    let street_paid = snapshot.street_paid[index]
        .checked_add(transfer)
        .ok_or(ActionError::Arithmetic)?;
    let hand_paid = snapshot.commitments[index]
        .checked_add(transfer)
        .ok_or(ActionError::Arithmetic)?;
    let net_paid = snapshot.net_commitments[index]
        .checked_add(transfer)
        .ok_or(ActionError::Arithmetic)?;
    let pot = snapshot
        .pot
        .checked_add(transfer)
        .ok_or(ActionError::Arithmetic)?;
    let sequence = u32::try_from(snapshot.history.len()).map_err(|_| ActionError::Arithmetic)?;

    let full_raise = street_paid >= legal.min_full_raise_to && matches!(action, Action::RaiseTo(_));
    if matches!(action, Action::RaiseTo(_)) {
        let increment = street_paid
            .checked_sub(snapshot.price)
            .ok_or(ActionError::Arithmetic)?;
        if full_raise {
            snapshot.last_full_increment = increment;
        }
        snapshot.price = street_paid;
    }
    snapshot.stacks[index] = stack;
    snapshot.street_paid[index] = street_paid;
    snapshot.commitments[index] = hand_paid;
    snapshot.net_commitments[index] = net_paid;
    snapshot.pot = pot;
    snapshot.last_acted_price[index] = Some(snapshot.price);
    snapshot.pending[index] = false;
    if action == Action::Fold {
        snapshot.active[index] = false;
    }

    // Pending obligations include unmatched players after a short increase,
    // but that alone never grants individual raise rights.
    for other in 0..SEAT_COUNT {
        if other == index || !snapshot.active[other] || snapshot.stacks[other] == Chips::ZERO {
            snapshot.pending[other] = false;
        } else if full_raise || snapshot.street_paid[other] < snapshot.price {
            snapshot.pending[other] = true;
        }
    }
    snapshot.history.push(PublicEvent::Action(ActionEvent {
        sequence,
        street: snapshot.street,
        actor,
        action,
        total_after_action: street_paid,
        transfer,
    }));
    Ok(())
}
