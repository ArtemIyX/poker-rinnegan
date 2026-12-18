use rinnegan_cards::{CardError, Deal, HandRank, SeatIndex, best_seven};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{ActionError, Chips, SEAT_COUNT, Seat};

/// An isolated, pre-payout ledger. Validation is performed before any awards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettlementInput {
    pub initial_stacks: [Chips; SEAT_COUNT],
    pub stacks: [Chips; SEAT_COUNT],
    pub commitments: [Chips; SEAT_COUNT],
    pub active: [bool; SEAT_COUNT],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PotTier {
    pub lower: Chips,
    pub upper: Chips,
    pub amount: Chips,
    pub contributors: [bool; SEAT_COUNT],
    pub eligible: [bool; SEAT_COUNT],
    pub winners: [bool; SEAT_COUNT],
    pub awards: [Chips; SEAT_COUNT],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    pub original_commitments: [Chips; SEAT_COUNT],
    pub net_commitments: [Chips; SEAT_COUNT],
    pub refunds: [Chips; SEAT_COUNT],
    pub awards: [Chips; SEAT_COUNT],
    pub final_stacks: [Chips; SEAT_COUNT],
    pub utilities: [i64; SEAT_COUNT],
    pub tiers: Vec<PotTier>,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum SettlementError {
    #[error("chip arithmetic overflow or underflow during settlement")]
    Arithmetic,
    #[error("invalid initial stack for seat {seat}; expected 10000 chips")]
    StartingStack { seat: Seat },
    #[error("starting stack and payments do not balance for seat {seat}")]
    SeatAccounting { seat: Seat },
    #[error("settlement has no live seat")]
    NoLiveSeat,
    #[error("showdown requires a trusted deal")]
    MissingDeal,
    #[error("contribution tier ending at {upper:?} has no eligible live seat")]
    NoEligibleTier { upper: Chips },
    #[error(transparent)]
    Card(#[from] CardError),
    #[error("settlement invariant failed: {0}")]
    InvalidLedger(&'static str),
}

fn total(amounts: &[Chips]) -> Result<Chips, SettlementError> {
    amounts.iter().try_fold(Chips::ZERO, |sum, &amount| {
        sum.checked_add(amount).ok_or(SettlementError::Arithmetic)
    })
}

pub(crate) fn sum_chips(amounts: &[Chips]) -> Result<Chips, ActionError> {
    total(amounts).map_err(|_| ActionError::Arithmetic)
}

fn add(left: Chips, right: Chips) -> Result<Chips, SettlementError> {
    left.checked_add(right).ok_or(SettlementError::Arithmetic)
}

fn subtract(left: Chips, right: Chips) -> Result<Chips, SettlementError> {
    left.checked_sub(right).ok_or(SettlementError::Arithmetic)
}

fn validate(input: &SettlementInput) -> Result<(), SettlementError> {
    for seat in Seat::ORDER {
        let index = seat.index();
        if input.initial_stacks[index] != Chips::new(10_000) {
            return Err(SettlementError::StartingStack { seat });
        }
        if add(input.stacks[index], input.commitments[index])? != input.initial_stacks[index] {
            return Err(SettlementError::SeatAccounting { seat });
        }
    }

    if !input.active.contains(&true) {
        return Err(SettlementError::NoLiveSeat);
    }

    Ok(())
}

fn rank_eligible(
    deal: &Deal,
    eligible: &[bool; SEAT_COUNT],
    ranks: &mut [Option<HandRank>; SEAT_COUNT],
) -> Result<[bool; SEAT_COUNT], SettlementError> {
    let board = deal.board();
    let mut best = None;

    for seat in Seat::ORDER {
        let index = seat.index();
        if !eligible[index] {
            continue;
        }
        let rank = if let Some(rank) = ranks[index] {
            rank
        } else {
            let holes = deal.hole_cards(SeatIndex::try_from(index as u8)?);
            let rank = best_seven([
                holes[0], holes[1], board[0], board[1], board[2], board[3], board[4],
            ])?;
            ranks[index] = Some(rank);
            rank
        };
        best = Some(best.map_or(rank, |previous: HandRank| previous.max(rank)));
    }

    Ok(std::array::from_fn(|index| {
        eligible[index] && ranks[index] == best
    }))
}

fn distribute(
    amount: Chips,
    winners: &[bool; SEAT_COUNT],
) -> Result<[Chips; SEAT_COUNT], SettlementError> {
    let winner_count = winners.iter().filter(|&&winner| winner).count() as u64;
    let share = amount
        .get()
        .checked_div(winner_count)
        .ok_or(SettlementError::InvalidLedger("tier has no winner"))?;
    let mut remainder = amount.get() % winner_count;
    let mut awards = [Chips::ZERO; SEAT_COUNT];

    // Start immediately clockwise after BTN; BTN receives an odd chip last.
    for offset in 1..=SEAT_COUNT {
        let index = Seat::ORDER[offset % SEAT_COUNT].index();
        if winners[index] {
            let odd = u64::from(remainder != 0);
            remainder -= odd;
            awards[index] = add(Chips::new(share), Chips::new(odd))?;
        }
    }
    Ok(awards)
}

/// Resolve all contribution tiers using checked, owned intermediate values.
/// No partial payout can escape if validation, ranking or accounting fails.
pub fn settle_ledger(
    input: SettlementInput,
    deal: Option<&Deal>,
) -> Result<Settlement, SettlementError> {
    validate(&input)?;

    let live_count = input.active.iter().filter(|&&active| active).count();
    if live_count > 1 && deal.is_none() {
        return Err(SettlementError::MissingDeal);
    }

    let mut net_commitments = input.commitments;
    let mut refunds = [Chips::ZERO; SEAT_COUNT];
    let mut awards = [Chips::ZERO; SEAT_COUNT];
    let mut levels = net_commitments;
    levels.sort_unstable();

    // A unique highest payment is unmatched to the extent it exceeds the
    // second-highest payment. It is returned once, before forming tiers.
    let largest = levels[SEAT_COUNT - 1];
    let runner_up = levels[SEAT_COUNT - 2];
    let excess = subtract(largest, runner_up)?;
    if excess != Chips::ZERO {
        let index = net_commitments
            .iter()
            .position(|&amount| amount == largest)
            .ok_or(SettlementError::InvalidLedger(
                "highest contributor missing",
            ))?;
        refunds[index] = excess;
        net_commitments[index] = subtract(net_commitments[index], excess)?;
        levels[SEAT_COUNT - 1] = runner_up;
    }

    let mut tiers = Vec::new();
    let mut lower = Chips::ZERO;
    let mut ranks = [None; SEAT_COUNT];
    for upper in levels {
        if upper == lower {
            continue;
        }

        let contributors = net_commitments.map(|paid| paid >= upper);
        let eligible = std::array::from_fn(|index| contributors[index] && input.active[index]);
        let contributor_count = contributors.iter().filter(|&&value| value).count() as u64;
        let height = subtract(upper, lower)?;
        let amount = Chips::new(
            height
                .get()
                .checked_mul(contributor_count)
                .ok_or(SettlementError::Arithmetic)?,
        );

        let eligible_count = eligible.iter().filter(|&&value| value).count();
        let winners = match eligible_count {
            0 => return Err(SettlementError::NoEligibleTier { upper }),
            1 => eligible,
            _ => rank_eligible(
                deal.ok_or(SettlementError::MissingDeal)?,
                &eligible,
                &mut ranks,
            )?,
        };

        let tier_awards = distribute(amount, &winners)?;
        for (award, tier_award) in awards.iter_mut().zip(tier_awards) {
            *award = add(*award, tier_award)?;
        }
        tiers.push(PotTier {
            lower,
            upper,
            amount,
            contributors,
            eligible,
            winners,
            awards: tier_awards,
        });
        lower = upper;
    }

    let mut final_stacks = input.stacks;
    let mut utilities = [0; SEAT_COUNT];
    for index in 0..SEAT_COUNT {
        if add(net_commitments[index], refunds[index])? != input.commitments[index] {
            return Err(SettlementError::InvalidLedger(
                "commitments and refunds disagree",
            ));
        }
        final_stacks[index] = add(add(final_stacks[index], refunds[index])?, awards[index])?;
        let stack =
            i64::try_from(final_stacks[index].get()).map_err(|_| SettlementError::Arithmetic)?;
        let initial = i64::try_from(input.initial_stacks[index].get())
            .map_err(|_| SettlementError::Arithmetic)?;
        utilities[index] = stack
            .checked_sub(initial)
            .ok_or(SettlementError::Arithmetic)?;
    }

    let tier_total = tiers
        .iter()
        .try_fold(Chips::ZERO, |sum, tier| add(sum, tier.amount))?;
    if total(&net_commitments)? != tier_total || total(&awards)? != tier_total {
        return Err(SettlementError::InvalidLedger(
            "tier and award totals disagree",
        ));
    }
    if total(&final_stacks)? != total(&input.initial_stacks)? || utilities.iter().sum::<i64>() != 0
    {
        return Err(SettlementError::InvalidLedger(
            "payout does not conserve chips",
        ));
    }

    Ok(Settlement {
        original_commitments: input.commitments,
        net_commitments,
        refunds,
        awards,
        final_stacks,
        utilities,
        tiers,
    })
}
