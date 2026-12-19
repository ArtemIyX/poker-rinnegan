//! Immutable extensive-form fixture tree and validated strategy rows.

use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use thiserror::Error;

/// The absolute tolerance for validation of normalized probabilities.
pub const PROBABILITY_TOLERANCE: f64 = 1e-12;

pub type NodeId = usize;
pub type RowId = usize;
pub type Seat = usize;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Action {
    Check,
    Bet,
    Call,
    Fold,
    Raise,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Rank {
    Jack,
    Queen,
    King,
}

impl Rank {
    pub const ALL: [Self; 3] = [Self::Jack, Self::Queen, Self::King];

    pub const fn index(self) -> usize {
        match self {
            Self::Jack => 0,
            Self::Queen => 1,
            Self::King => 2,
        }
    }
}

/// Exactly the information visible to an acting player at a decision.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct InfoKey {
    pub actor: Seat,
    pub private_rank: Rank,
    pub public_rank: Option<Rank>,
    pub history: Vec<Action>,
}

/// One information set and its canonical legal action order.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InfoRow {
    pub key: InfoKey,
    pub actions: Vec<Action>,
}

/// Children correspond one-to-one, in order, to the legal actions of the row.
/// Terminal utility is net chips, with unused seat slots equal to zero.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Terminal([f64; 3]),
    Decision { row: RowId, children: Vec<NodeId> },
}

/// A complete private realization of chance. Public cards remain latent until
/// indicated by the decision key. Two-seat games leave private[2] unused.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Deal {
    pub root: NodeId,
    pub probability: f64,
    pub private: [Rank; 3],
    pub public: Option<Rank>,
    pub physical: [u8; 3],
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum CfrError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    InvalidDetail(String),
}

#[derive(Clone, Debug)]
pub struct Game {
    seats: usize,
    rows: Arc<[InfoRow]>,
    nodes: Vec<Node>,
    deals: Vec<Deal>,
}

impl Game {
    /// Construct a validated, acyclic, fully reachable game graph.
    ///
    /// Rows must be strictly sorted by key and children must precede parents
    /// in storage. All histories of the same information set must share the
    /// same ordered sequence of the acting player's earlier decisions.
    pub fn new(
        seats: usize,
        rows: Vec<InfoRow>,
        nodes: Vec<Node>,
        deals: Vec<Deal>,
    ) -> Result<Self, CfrError> {
        if !(2..=3).contains(&seats) {
            return Err(CfrError::Invalid("tiny games require two or three seats"));
        }
        if rows.windows(2).any(|pair| pair[0].key >= pair[1].key) {
            return Err(CfrError::Invalid(
                "information-set keys are not strictly ordered",
            ));
        }
        for row in &rows {
            if row.key.actor >= seats
                || row.actions.is_empty()
                || row
                    .actions
                    .iter()
                    .enumerate()
                    .any(|(i, action)| row.actions[..i].contains(action))
            {
                return Err(CfrError::Invalid(
                    "invalid information-set actor or actions",
                ));
            }
        }
        for (id, node) in nodes.iter().enumerate() {
            match node {
                Node::Terminal(utilities) => {
                    let total: f64 = utilities[..seats].iter().sum();
                    if utilities.iter().any(|utility| !utility.is_finite())
                        || utilities[seats..].iter().any(|utility| *utility != 0.0)
                        || !total.is_finite()
                        || total.abs() > PROBABILITY_TOLERANCE
                    {
                        return Err(CfrError::Invalid("invalid terminal utility"));
                    }
                }
                Node::Decision { row, children } => {
                    let row = rows
                        .get(*row)
                        .ok_or(CfrError::Invalid("unknown information-set row"))?;
                    if children.len() != row.actions.len()
                        || children.iter().any(|child| *child >= id)
                    {
                        return Err(CfrError::Invalid("invalid decision children"));
                    }
                }
            }
        }
        validate_probability_row(deals.iter().map(|deal| deal.probability))?;
        if deals
            .iter()
            .any(|deal| deal.probability <= 0.0 || deal.root >= nodes.len())
        {
            return Err(CfrError::Invalid("invalid chance deal"));
        }
        let game = Self {
            seats,
            rows: rows.into(),
            nodes,
            deals,
        };
        game.validate_histories()?;
        Ok(game)
    }

    pub const fn seats(&self) -> usize {
        self.seats
    }

    pub fn rows(&self) -> &[InfoRow] {
        &self.rows
    }

    pub(crate) fn domain(&self) -> &Arc<[InfoRow]> {
        &self.rows
    }

    /// Access a node ID obtained from a validated deal or decision.
    ///
    /// # Panics
    /// Panics if the ID does not belong to this game's node domain.
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    /// Safely look up an externally supplied node ID.
    pub fn try_node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id)
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn deals(&self) -> &[Deal] {
        &self.deals
    }

    fn validate_histories(&self) -> Result<(), CfrError> {
        let mut validation = HistoryValidation {
            own_paths: vec![None; self.rows.len()],
            visited: vec![false; self.nodes.len()],
            paths: std::array::from_fn(|_| Vec::new()),
            history: Vec::new(),
            visits: 0,
        };
        for deal in &self.deals {
            self.visit_history(deal.root, deal, &mut validation)?;
        }
        if validation.own_paths.iter().any(Option::is_none) || validation.visited.contains(&false) {
            return Err(CfrError::Invalid("unreachable node or information set"));
        }
        Ok(())
    }

    fn visit_history(
        &self,
        id: NodeId,
        deal: &Deal,
        validation: &mut HistoryValidation,
    ) -> Result<(), CfrError> {
        // Tiny games have short action histories. Bound the depth and unfolded
        // graph size even if a caller supplies a highly shared custom DAG.
        const MAX_DEPTH: usize = 32;
        const MAX_VISITS: usize = 1_000_000;
        validation.visits += 1;
        if validation.visits > MAX_VISITS || validation.history.len() > MAX_DEPTH {
            return Err(CfrError::Invalid("tiny-game history bound exceeded"));
        }
        validation.visited[id] = true;
        if let Node::Decision { row, children } = self.node(id) {
            let info = &self.rows[*row];
            let actor = info.key.actor;
            if info.key.private_rank != deal.private[actor]
                || info.key.public_rank.is_some() && info.key.public_rank != deal.public
                || info.key.history != validation.history
            {
                return Err(CfrError::Invalid("observation does not match history"));
            }
            match &validation.own_paths[*row] {
                Some(previous) if previous != &validation.paths[actor] => {
                    return Err(CfrError::Invalid("inconsistent information-set own reach"));
                }
                Some(_) => {}
                None => validation.own_paths[*row] = Some(validation.paths[actor].clone()),
            }
            for (&action, &child) in info.actions.iter().zip(children) {
                validation.paths[actor].push((*row, action));
                validation.history.push(action);
                self.visit_history(child, deal, validation)?;
                validation.history.pop();
                validation.paths[actor].pop();
            }
        }
        Ok(())
    }
}

struct HistoryValidation {
    own_paths: Vec<Option<Vec<(RowId, Action)>>>,
    visited: Vec<bool>,
    paths: [Vec<(RowId, Action)>; 3],
    history: Vec<Action>,
    visits: usize,
}

/// A complete immutable strategy bound to a specific ordered row domain.
#[derive(Clone, Debug)]
pub struct Profile {
    domain: Arc<[InfoRow]>,
    rows: Vec<Vec<f64>>,
}

impl Profile {
    pub fn new(game: &Game, rows: Vec<Vec<f64>>) -> Result<Self, CfrError> {
        let profile = Self {
            domain: Arc::clone(&game.rows),
            rows,
        };
        profile.validate(game)?;
        Ok(profile)
    }

    pub fn uniform(game: &Game) -> Self {
        let rows = game
            .rows()
            .iter()
            .map(|row| {
                let count = row.actions.len();
                vec![1.0 / count as f64; count]
            })
            .collect();
        Self {
            domain: Arc::clone(&game.rows),
            rows,
        }
    }

    /// Access probabilities for a row ID from the bound game's domain.
    ///
    /// # Panics
    /// Panics if the ID does not belong to this profile's row domain.
    pub fn row(&self, id: RowId) -> &[f64] {
        &self.rows[id]
    }

    /// Safely look up an externally supplied row ID.
    pub fn try_row(&self, id: RowId) -> Option<&[f64]> {
        self.rows.get(id).map(Vec::as_slice)
    }

    pub fn rows(&self) -> &[Vec<f64>] {
        &self.rows
    }

    pub fn validate(&self, game: &Game) -> Result<(), CfrError> {
        if (!Arc::ptr_eq(&self.domain, &game.rows) && self.domain != game.rows)
            || self.rows.len() != game.rows.len()
        {
            return Err(CfrError::Invalid("profile information-set domain mismatch"));
        }
        for (row, info) in self.rows.iter().zip(game.rows()) {
            if row.len() != info.actions.len() {
                return Err(CfrError::Invalid("profile action domain mismatch"));
            }
            validate_probability_row(row.iter().copied())?;
        }
        Ok(())
    }
}

pub(crate) fn validate_probability_row(
    values: impl IntoIterator<Item = f64>,
) -> Result<(), CfrError> {
    let mut total = 0.0;
    for probability in values {
        if !probability.is_finite() || !(0.0..=1.0).contains(&probability) {
            return Err(CfrError::Invalid("invalid probability"));
        }
        total += probability;
    }
    if (total - 1.0).abs() > PROBABILITY_TOLERANCE {
        return Err(CfrError::Invalid("probability mass does not sum to one"));
    }
    Ok(())
}

/// Construction-only helper that shares rows across hidden realizations.
pub(crate) struct Builder {
    rows: Vec<InfoRow>,
    row_ids: BTreeMap<InfoKey, RowId>,
    nodes: Vec<Node>,
}

impl Builder {
    pub(crate) fn new() -> Self {
        Self {
            rows: Vec::new(),
            row_ids: BTreeMap::new(),
            nodes: Vec::new(),
        }
    }

    pub(crate) fn terminal(&mut self, values: [f64; 3]) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node::Terminal(values));
        id
    }

    pub(crate) fn decision(
        &mut self,
        key: InfoKey,
        branches: Vec<(Action, NodeId)>,
    ) -> Result<NodeId, CfrError> {
        let (actions, children): (Vec<_>, Vec<_>) = branches.into_iter().unzip();
        let row = if let Some(&row) = self.row_ids.get(&key) {
            if self.rows[row].actions != actions {
                return Err(CfrError::Invalid(
                    "inconsistent legal actions for shared key",
                ));
            }
            row
        } else {
            let row = self.rows.len();
            self.row_ids.insert(key.clone(), row);
            self.rows.push(InfoRow { key, actions });
            row
        };
        let id = self.nodes.len();
        self.nodes.push(Node::Decision { row, children });
        Ok(id)
    }

    pub(crate) fn finish(mut self, seats: usize, deals: Vec<Deal>) -> Result<Game, CfrError> {
        // Assign row indexes in key order once while leaving node IDs stable.
        let mut remap = vec![0; self.rows.len()];
        for (new, &old) in self.row_ids.values().enumerate() {
            remap[old] = new;
        }
        self.rows.sort_by(|left, right| left.key.cmp(&right.key));
        for node in &mut self.nodes {
            if let Node::Decision { row, .. } = node {
                *row = remap[*row];
            }
        }
        Game::new(seats, self.rows, self.nodes, deals)
    }
}
