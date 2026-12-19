//! Two-player Kuhn poker with literal independent strategy fixtures.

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
            let private = [first, second, Rank::Jack];
            deals.push(Deal {
                root: build(&mut builder, private, &mut Vec::new())?,
                probability: 1.0 / 6.0,
                private,
                public: None,
                physical: [first.index() as u8, second.index() as u8, u8::MAX],
            });
        }
    }
    builder.finish(2, deals)
}

fn build(
    builder: &mut Builder,
    private: [Rank; 3],
    history: &mut Vec<Action>,
) -> Result<NodeId, CfrError> {
    let winner = usize::from(private[1] > private[0]);
    let (actor, actions): (usize, &[Action]) = match history.as_slice() {
        [] => (0, &[Check, Bet]),
        [Check] => (1, &[Check, Bet]),
        [Bet] => (1, &[Fold, Call]),
        [Check, Bet] => (0, &[Fold, Call]),
        [Check, Check] => return Ok(payout(builder, winner, 1.0)),
        [Bet, Call] | [Check, Bet, Call] => return Ok(payout(builder, winner, 2.0)),
        [Bet, Fold] => return Ok(payout(builder, 0, 1.0)),
        [Check, Bet, Fold] => return Ok(payout(builder, 1, 1.0)),
        _ => return Err(CfrError::Invalid("invalid Kuhn history")),
    };
    let key = InfoKey {
        actor,
        private_rank: private[actor],
        public_rank: None,
        history: history.clone(),
    };
    let mut branches = Vec::with_capacity(actions.len());
    for &action in actions {
        history.push(action);
        let child = build(builder, private, history)?;
        history.pop();
        branches.push((action, child));
    }
    builder.decision(key, branches)
}

fn payout(builder: &mut Builder, winner: usize, amount: f64) -> NodeId {
    let mut utility = [-amount, -amount, 0.0];
    utility[winner] = amount;
    builder.terminal(utility)
}

/// Known analytic Kuhn equilibrium in J/Q/K order.
pub fn equilibrium(game: &Game) -> Result<Profile, CfrError> {
    literal_profile(
        game,
        [
            [1.0 / 3.0, 0.0, 1.0],
            [0.0, 2.0 / 3.0, 1.0],
            [1.0 / 3.0, 0.0, 1.0],
            [0.0, 1.0 / 3.0, 1.0],
        ],
    )
}

/// Separate nonuniform profile used to check sampled action deltas.
pub fn frozen_profile(game: &Game) -> Result<Profile, CfrError> {
    literal_profile(
        game,
        [
            [0.0, 0.47, 1.0],
            [0.2, 0.7, 0.9],
            [0.15, 0.6, 1.0],
            [0.0, 0.3, 0.85],
        ],
    )
}

fn literal_profile(game: &Game, probabilities: [[f64; 3]; 4]) -> Result<Profile, CfrError> {
    if game.seats() != 2 || game.rows().len() != 12 {
        return Err(CfrError::Invalid("profile requires Kuhn information sets"));
    }
    let mut rows = Vec::with_capacity(12);
    for row in game.rows() {
        let index = match (row.key.actor, row.key.history.as_slice()) {
            (0, []) => 0,
            (0, [Check, Bet]) => 1,
            (1, [Check]) => 2,
            (1, [Bet]) => 3,
            _ => return Err(CfrError::Invalid("profile requires Kuhn observations")),
        };
        let aggressive = match index {
            0 | 2 => Bet,
            _ => Call,
        };
        if row.key.public_rank.is_some()
            || !row.actions.contains(&aggressive)
            || row.actions.len() != 2
        {
            return Err(CfrError::Invalid("profile requires Kuhn actions"));
        }
        let probability = probabilities[index][row.key.private_rank.index()];
        rows.push(
            row.actions
                .iter()
                .map(|action| {
                    if *action == aggressive {
                        probability
                    } else {
                        1.0 - probability
                    }
                })
                .collect(),
        );
    }
    Profile::new(game, rows)
}
