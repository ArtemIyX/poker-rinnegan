//! Three-player ante fixture with one bet and no raises.

use crate::Action;
use crate::Action::{Bet, Call, Check, Fold};
use crate::game::{Builder, CfrError, Deal, Game, InfoKey, NodeId, Profile, Rank};

pub fn game() -> Result<Game, CfrError> {
    let mut builder = Builder::new();
    let mut deals = Vec::with_capacity(6);
    for first in Rank::ALL {
        for second in Rank::ALL {
            if first == second {
                continue;
            }
            let third = Rank::ALL[3 - first.index() - second.index()];
            let private = [first, second, third];
            let root = build(&mut builder, private, Round::first(), &mut Vec::new())?;
            deals.push(Deal {
                root,
                probability: 1.0 / 6.0,
                private,
                public: None,
                physical: private.map(|rank| rank.index() as u8),
            });
        }
    }
    builder.finish(3, deals)
}

#[derive(Clone, Copy)]
struct Round {
    actor: usize,
    remaining: u8,
    bettor: Option<usize>,
    contributions: [u8; 3],
    live: [bool; 3],
}

impl Round {
    fn first() -> Self {
        Self {
            actor: 0,
            remaining: 3,
            bettor: None,
            contributions: [1; 3],
            live: [true; 3],
        }
    }
}

fn build(
    builder: &mut Builder,
    private: [Rank; 3],
    state: Round,
    history: &mut Vec<Action>,
) -> Result<NodeId, CfrError> {
    if state.remaining == 0 {
        let winner = (0..3)
            .filter(|&seat| state.live[seat])
            .max_by_key(|&seat| private[seat])
            .ok_or(CfrError::Invalid("three-seat game has no live player"))?;
        let pot: u8 = state.contributions.iter().sum();
        let mut utilities = state
            .contributions
            .map(|contribution| -f64::from(contribution));
        utilities[winner] += f64::from(pot);
        return Ok(builder.terminal(utilities));
    }
    let key = InfoKey {
        actor: state.actor,
        private_rank: private[state.actor],
        public_rank: None,
        history: history.clone(),
    };
    let actions = if state.bettor.is_some() {
        [Fold, Call]
    } else {
        [Check, Bet]
    };
    let mut branches = Vec::with_capacity(2);
    for action in actions {
        let mut next = state;
        match action {
            Check => next.remaining -= 1,
            Bet => {
                next.bettor = Some(state.actor);
                next.contributions[state.actor] += 1;
                // Both opponents respond even when they checked earlier.
                next.remaining = 2;
            }
            Fold => {
                next.live[state.actor] = false;
                next.remaining -= 1;
            }
            Call => {
                next.contributions[state.actor] += 1;
                next.remaining -= 1;
            }
            _ => return Err(CfrError::Invalid("unsupported three-seat action")),
        }
        next.actor = (state.actor + 1) % 3;
        history.push(action);
        let child = build(builder, private, next, history)?;
        history.pop();
        branches.push((action, child));
    }
    builder.decision(key, branches)
}

/// Frozen profile for every rank and seat; every check/call alternative is
/// the complement of the literal bet/call probability.
pub fn frozen_profile(game: &Game) -> Result<Profile, CfrError> {
    if game.seats() != 3 {
        return Err(CfrError::Invalid("profile requires three seats"));
    }
    let mut rows = Vec::with_capacity(game.rows().len());
    for row in game.rows() {
        let rank = row.key.private_rank.index();
        let probabilities = match row.actions.as_slice() {
            [Check, Bet] => {
                let bet = [0.1, 0.4, 0.9][rank];
                vec![1.0 - bet, bet]
            }
            [Fold, Call] => {
                let call = [0.0, 0.5, 1.0][rank];
                vec![1.0 - call, call]
            }
            _ => return Err(CfrError::Invalid("profile requires three-seat actions")),
        };
        rows.push(probabilities);
    }
    Profile::new(game, rows)
}
