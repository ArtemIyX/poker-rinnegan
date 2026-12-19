//! Exact profile evaluation and information-set-constrained best responses.

use crate::{CfrError, Game, Node, NodeId, Profile};

/// Best achievable utility and one action index per information set owned by
/// the responding player. Other players' rows have no selected action.
#[derive(Debug, Clone)]
pub struct BestResponse {
    pub utility: f64,
    pub actions: Vec<Option<usize>>,
}

/// The profile's values in seat order, individual deviations and two-seat measures.
#[derive(Debug, Clone)]
pub struct ResponseReport {
    pub profile_values: Vec<f64>,
    pub response_values: Vec<f64>,
    pub gains: Vec<f64>,
    pub nash_conv: Option<f64>,
    pub exploitability: Option<f64>,
}

/// Expected utility of a frozen profile over every ordered deal.
pub fn evaluate(game: &Game, profile: &Profile) -> Result<[f64; 3], CfrError> {
    profile.validate(game)?;
    let mut result = [0.0; 3];
    for deal in game.deals() {
        let value = evaluate_node(game, profile, deal.root);
        for (expected, utility) in result.iter_mut().zip(value) {
            *expected += deal.probability * utility;
        }
    }
    if result.iter().any(|value| !value.is_finite()) {
        return Err(CfrError::Invalid("nonfinite profile evaluation"));
    }
    Ok(result)
}

fn evaluate_node(game: &Game, profile: &Profile, id: NodeId) -> [f64; 3] {
    match game.node(id) {
        Node::Terminal(utilities) => *utilities,
        Node::Decision { row, children } => {
            let mut value = [0.0; 3];
            for (&child, probability) in children.iter().zip(profile.row(*row)) {
                for (expected, utility) in value.iter_mut().zip(evaluate_node(game, profile, child))
                {
                    *expected += probability * utility;
                }
            }
            value
        }
    }
}

/// Solve deepest information sets first using counterfactual continuation
/// weights. A single chosen action applies to all indistinguishable histories.
pub fn best_response(
    game: &Game,
    profile: &Profile,
    seat: usize,
) -> Result<BestResponse, CfrError> {
    profile.validate(game)?;
    if seat >= game.seats() {
        return Err(CfrError::Invalid("best-response seat outside game"));
    }
    let mut solver = Solver {
        game,
        profile,
        seat,
        histories: vec![Vec::new(); game.rows().len()],
        actions: vec![None; game.rows().len()],
    };
    for deal in game.deals() {
        solver.collect(deal.root, deal.probability);
    }
    let mut rows: Vec<_> = game
        .rows()
        .iter()
        .enumerate()
        .filter(|(_, row)| row.key.actor == seat)
        .collect();
    rows.sort_by_key(|(_, row)| std::cmp::Reverse(row.key.history.len()));

    for (row, info) in rows {
        let mut best = None;
        for action in 0..info.actions.len() {
            let mut score = 0.0;
            for &(id, weight) in &solver.histories[row] {
                let Node::Decision { children, .. } = game.node(id) else {
                    return Err(CfrError::Invalid("best-response history is not a decision"));
                };
                score += weight * solver.continuation(children[action])?;
            }
            if !score.is_finite() {
                return Err(CfrError::Invalid("nonfinite best-response score"));
            }
            // Strict comparison keeps the first legal action for exact ties.
            if best.is_none_or(|(_, value)| score > value) {
                best = Some((action, score));
            }
        }
        solver.actions[row] = best.map(|(action, _)| action);
    }

    let mut utility = 0.0;
    for deal in game.deals() {
        utility += deal.probability * solver.continuation(deal.root)?;
    }
    if !utility.is_finite() {
        return Err(CfrError::Invalid("nonfinite best-response utility"));
    }
    Ok(BestResponse {
        utility,
        actions: solver.actions,
    })
}

pub fn report(game: &Game, profile: &Profile) -> Result<ResponseReport, CfrError> {
    let values = evaluate(game, profile)?;
    let profile_values = values[..game.seats()].to_vec();
    let mut response_values = Vec::with_capacity(game.seats());
    let mut gains = Vec::with_capacity(game.seats());
    for (seat, value) in profile_values.iter().enumerate() {
        let response = best_response(game, profile, seat)?.utility;
        response_values.push(response);
        gains.push(response - value);
    }
    let nash_conv = (game.seats() == 2).then(|| gains.iter().sum::<f64>());
    Ok(ResponseReport {
        profile_values,
        response_values,
        gains,
        nash_conv,
        exploitability: nash_conv.map(|sum| sum / 2.0),
    })
}

struct Solver<'game> {
    game: &'game Game,
    profile: &'game Profile,
    seat: usize,
    histories: Vec<Vec<(NodeId, f64)>>,
    actions: Vec<Option<usize>>,
}

impl Solver<'_> {
    fn collect(&mut self, node: NodeId, reach: f64) {
        let game = self.game;
        if let Node::Decision { row, children } = game.node(node) {
            if game.rows()[*row].key.actor == self.seat {
                self.histories[*row].push((node, reach));
                for &child in children {
                    self.collect(child, reach);
                }
            } else {
                for (&child, &probability) in children.iter().zip(self.profile.row(*row)) {
                    self.collect(child, reach * probability);
                }
            }
        }
    }

    fn continuation(&self, node: NodeId) -> Result<f64, CfrError> {
        match self.game.node(node) {
            Node::Terminal(utilities) => Ok(utilities[self.seat]),
            Node::Decision { row, children } if self.game.rows()[*row].key.actor == self.seat => {
                let action = self.actions[*row]
                    .ok_or(CfrError::Invalid("unresolved downstream information set"))?;
                self.continuation(children[action])
            }
            Node::Decision { row, children } => {
                let mut value = 0.0;
                for (&child, probability) in children.iter().zip(self.profile.row(*row)) {
                    value += probability * self.continuation(child)?;
                }
                Ok(value)
            }
        }
    }
}
