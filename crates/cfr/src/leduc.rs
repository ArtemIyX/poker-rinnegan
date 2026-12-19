//! Two-round fixed-limit Leduc poker.

use crate::Action;
use crate::Action::{Bet, Call, Check, Fold, Raise};
use crate::game::{Builder, CfrError, Deal, Game, InfoKey, NodeId, Rank};

/// Two physical copies of each rank; copy IDs never enter information sets.
pub fn game() -> Result<Game, CfrError> {
    let mut builder = Builder::new();
    let mut deals = Vec::with_capacity(120);
    for first in 0..6 {
        for second in 0..6 {
            for board in 0..6 {
                if first == second || first == board || second == board {
                    continue;
                }
                let private = [Rank::ALL[first / 2], Rank::ALL[second / 2], Rank::Jack];
                let public = Rank::ALL[board / 2];
                let root = build(
                    &mut builder,
                    private,
                    public,
                    Round::first(),
                    &mut Vec::new(),
                )?;
                deals.push(Deal {
                    root,
                    probability: 1.0 / 120.0,
                    private,
                    public: Some(public),
                    physical: [first as u8, second as u8, board as u8],
                });
            }
        }
    }
    builder.finish(2, deals)
}

#[derive(Clone, Copy)]
struct Round {
    index: usize,
    actor: usize,
    total: [u8; 2],
    wager: [u8; 2],
    raises: u8,
    previous_check: bool,
}

impl Round {
    fn first() -> Self {
        Self {
            index: 0,
            actor: 0,
            total: [1, 1],
            wager: [0; 2],
            raises: 0,
            previous_check: false,
        }
    }

    fn second(self) -> Self {
        Self {
            index: 1,
            total: self.total,
            ..Self::first()
        }
    }

    fn bet_size(self) -> u8 {
        [2, 4][self.index]
    }

    fn legal(self) -> &'static [Action] {
        if self.wager == [0, 0] {
            &[Check, Bet]
        } else if self.raises < 2 {
            &[Fold, Call, Raise]
        } else {
            &[Fold, Call]
        }
    }

    fn put_in(&mut self, amount: u8) {
        self.total[self.actor] += amount;
        self.wager[self.actor] += amount;
    }
}

fn build(
    builder: &mut Builder,
    private: [Rank; 3],
    public: Rank,
    state: Round,
    history: &mut Vec<Action>,
) -> Result<NodeId, CfrError> {
    let key = InfoKey {
        actor: state.actor,
        private_rank: private[state.actor],
        public_rank: (state.index == 1).then_some(public),
        history: history.clone(),
    };
    let actions = state.legal();
    let mut branches = Vec::with_capacity(actions.len());
    for &action in actions {
        history.push(action);
        let child = advance(builder, private, public, state, history, action)?;
        history.pop();
        branches.push((action, child));
    }
    builder.decision(key, branches)
}

fn advance(
    builder: &mut Builder,
    private: [Rank; 3],
    public: Rank,
    mut state: Round,
    history: &mut Vec<Action>,
    action: Action,
) -> Result<NodeId, CfrError> {
    let opponent = 1 - state.actor;
    let to_call = state.wager[opponent].saturating_sub(state.wager[state.actor]);
    match action {
        Fold => {
            return Ok(settlement(
                builder,
                state.total,
                [opponent == 0, opponent == 1],
            ));
        }
        Call => {
            state.put_in(to_call);
            return end_round(builder, private, public, state, history);
        }
        Check if state.previous_check => {
            return end_round(builder, private, public, state, history);
        }
        Check => state.previous_check = true,
        Bet => state.put_in(state.bet_size()),
        Raise => {
            state.put_in(to_call + state.bet_size());
            state.raises += 1;
        }
    }
    state.actor = opponent;
    build(builder, private, public, state, history)
}

fn end_round(
    builder: &mut Builder,
    private: [Rank; 3],
    public: Rank,
    state: Round,
    history: &mut Vec<Action>,
) -> Result<NodeId, CfrError> {
    if state.index == 0 {
        return build(builder, private, public, state.second(), history);
    }
    let first = (private[0] == public, private[0]);
    let second = (private[1] == public, private[1]);
    Ok(settlement(
        builder,
        state.total,
        [first >= second, second >= first],
    ))
}

fn settlement(builder: &mut Builder, total: [u8; 2], winners: [bool; 2]) -> NodeId {
    let pot = f64::from(total[0]) + f64::from(total[1]);
    let share = pot / f64::from(u8::from(winners[0]) + u8::from(winners[1]));
    let utility = [
        f64::from(u8::from(winners[0])) * share - f64::from(total[0]),
        f64::from(u8::from(winners[1])) * share - f64::from(total[1]),
        0.0,
    ];
    builder.terminal(utility)
}
