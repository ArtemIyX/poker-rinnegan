use serde::{Deserialize, Serialize};

use crate::{ActionError, Chips, SEAT_COUNT, Seat};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    pub winner: Seat,
    pub refunds: [Chips; SEAT_COUNT],
    pub awards: [Chips; SEAT_COUNT],
}

pub(crate) fn sum_chips(amounts: &[Chips]) -> Result<Chips, ActionError> {
    amounts.iter().try_fold(Chips::ZERO, |total, amount| {
        total.checked_add(*amount).ok_or(ActionError::Arithmetic)
    })
}

/// Refund the unique unmatched excess before awarding the contested chips.
pub(crate) fn uncontested(
    winner: Seat,
    stacks: &mut [Chips; SEAT_COUNT],
    net_commitments: &mut [Chips; SEAT_COUNT],
) -> Result<Settlement, ActionError> {
    let mut refunds = [Chips::ZERO; SEAT_COUNT];
    let mut awards = [Chips::ZERO; SEAT_COUNT];

    let mut ordered = *net_commitments;
    ordered.sort_unstable();
    let largest = ordered[SEAT_COUNT - 1];
    let runner_up = ordered[SEAT_COUNT - 2];
    let excess = largest
        .checked_sub(runner_up)
        .ok_or(ActionError::Arithmetic)?;

    if excess != Chips::ZERO {
        let index = net_commitments
            .iter()
            .position(|amount| *amount == largest)
            .ok_or(ActionError::Invariant("unmatched contributor missing"))?;
        refunds[index] = excess;
        net_commitments[index] = net_commitments[index]
            .checked_sub(excess)
            .ok_or(ActionError::Arithmetic)?;
        stacks[index] = stacks[index]
            .checked_add(excess)
            .ok_or(ActionError::Arithmetic)?;
    }

    let award = sum_chips(net_commitments)?;
    let winner_index = winner.index();
    awards[winner_index] = award;
    stacks[winner_index] = stacks[winner_index]
        .checked_add(award)
        .ok_or(ActionError::Arithmetic)?;

    Ok(Settlement {
        winner,
        refunds,
        awards,
    })
}
