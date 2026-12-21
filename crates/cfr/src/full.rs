//! Independent full-tree CFR with simultaneous regret updates.

use crate::{CfrError, Game, Node, NodeId, Profile, average::ReachAverage};

const MAX_ACTIONS: usize = 5;

fn zero_rows(game: &Game) -> Vec<Vec<f64>> {
    game.rows()
        .iter()
        .map(|row| vec![0.0; row.actions.len()])
        .collect()
}

/// Normalize positive regrets; use a uniform policy when all are nonpositive.
pub fn regret_matching(regrets: &[f64]) -> Result<Vec<f64>, CfrError> {
    if regrets.is_empty() || regrets.iter().any(|regret| !regret.is_finite()) {
        return Err(CfrError::Invalid("invalid regret row"));
    }
    let positive: f64 = regrets.iter().map(|regret| regret.max(0.0)).sum();
    if positive == 0.0 {
        return Ok(vec![1.0 / regrets.len() as f64; regrets.len()]);
    }
    if !positive.is_finite() {
        return Err(CfrError::Invalid("nonfinite total positive regret"));
    }
    Ok(regrets
        .iter()
        .map(|regret| regret.max(0.0) / positive)
        .collect())
}

/// Normalize stored binary32 regrets after exact binary64 widening. No
/// intermediate regret buffer is needed, and all arithmetic is binary64.
pub fn f32_regret_matching(regrets: &[f32]) -> Result<Vec<f64>, CfrError> {
    if regrets.is_empty() || regrets.iter().any(|regret| !regret.is_finite()) {
        return Err(CfrError::Invalid("invalid regret row"));
    }
    let positive: f64 = regrets
        .iter()
        .map(|&regret| f64::from(regret).max(0.0))
        .sum();
    let policy = if positive == 0.0 {
        vec![1.0 / regrets.len() as f64; regrets.len()]
    } else {
        regrets
            .iter()
            .map(|&regret| f64::from(regret).max(0.0) / positive)
            .collect()
    };
    if !positive.is_finite()
        || policy
            .iter()
            .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        || (policy.iter().sum::<f64>() - 1.0).abs() > 1e-12
    {
        return Err(CfrError::Invalid("invalid widened binary32 regret policy"));
    }
    Ok(policy)
}

/// Normalize positive fixed-point regret units using an exact widened sum.
/// The common scale cancels from every probability.
pub fn integer_regret_matching(regrets: &[i32]) -> Result<Vec<f64>, CfrError> {
    if regrets.is_empty() {
        return Err(CfrError::Invalid("invalid regret row"));
    }
    let positive = regrets.iter().try_fold(0_u64, |sum, regret| {
        sum.checked_add(regret.max(&0).unsigned_abs().into())
            .ok_or(CfrError::Invalid("integer positive regret sum overflow"))
    })?;
    if positive == 0 {
        return Ok(vec![1.0 / regrets.len() as f64; regrets.len()]);
    }
    Ok(regrets
        .iter()
        .map(|&regret| f64::from(regret.max(0)) / positive as f64)
        .collect())
}

/// Freeze one policy for the whole traversal.
pub fn profile_from_regrets(game: &Game, regrets: &[Vec<f64>]) -> Result<Profile, CfrError> {
    if regrets.len() != game.rows().len()
        || regrets
            .iter()
            .zip(game.rows())
            .any(|(regret, row)| regret.len() != row.actions.len())
    {
        return Err(CfrError::Invalid("regret rows do not match game domain"));
    }
    let policy = regrets
        .iter()
        .map(|row| regret_matching(row))
        .collect::<Result<_, _>>()?;
    Profile::new(game, policy)
}

/// Evaluate one row's unit-reach instantaneous regrets.
pub fn unit_regrets(policy: &[f64], values: &[f64]) -> Result<(f64, Vec<f64>), CfrError> {
    if policy.is_empty()
        || policy.len() != values.len()
        || policy
            .iter()
            .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        || (policy.iter().sum::<f64>() - 1.0).abs() > 1e-12
        || values.iter().any(|v| !v.is_finite())
    {
        return Err(CfrError::Invalid("invalid regret calculation input"));
    }
    let value = policy.iter().zip(values).map(|(p, v)| p * v).sum::<f64>();
    let regrets: Vec<_> = values.iter().map(|action| action - value).collect();
    if !value.is_finite() || regrets.iter().any(|r| !r.is_finite()) {
        return Err(CfrError::Invalid("nonfinite unit regret"));
    }
    Ok((value, regrets))
}

/// Exact counterfactual regret increment for every information set and action.
pub fn full_tree_deltas(game: &Game, profile: &Profile) -> Result<Vec<Vec<f64>>, CfrError> {
    profile.validate(game)?;
    let mut deltas = zero_rows(game);
    let mut own_reaches = vec![None; game.rows().len()];
    traverse(game, profile, &mut deltas, &mut own_reaches)?;
    Ok(deltas)
}

/// Frozen simultaneous exact CFR trainer. Scratch buffers are reused every iteration.
#[derive(Debug)]
pub struct FullTreeTrainer<'game> {
    game: &'game Game,
    regrets: Vec<Vec<f64>>,
    deltas: Vec<Vec<f64>>,
    own_reaches: Vec<Option<f64>>,
    average: ReachAverage<'game>,
    iterations: u64,
}

impl<'game> FullTreeTrainer<'game> {
    pub fn new(game: &'game Game) -> Self {
        Self {
            game,
            regrets: zero_rows(game),
            deltas: zero_rows(game),
            own_reaches: vec![None; game.rows().len()],
            average: ReachAverage::new(game),
            iterations: 0,
        }
    }

    pub fn regrets(&self) -> &[Vec<f64>] {
        &self.regrets
    }

    pub fn average(&self) -> &ReachAverage<'game> {
        &self.average
    }

    pub fn iterations(&self) -> u64 {
        self.iterations
    }

    pub fn profile(&self) -> Result<Profile, CfrError> {
        profile_from_regrets(self.game, &self.regrets)
    }

    /// Return the expected utilities of the frozen strategy just traversed.
    /// No cumulative state changes unless the complete iteration validates.
    pub fn iterate(&mut self) -> Result<[f64; 3], CfrError> {
        let next_iteration = self
            .iterations
            .checked_add(1)
            .ok_or(CfrError::Invalid("iteration counter overflow"))?;
        let profile = self.profile()?;
        self.deltas.iter_mut().for_each(|row| row.fill(0.0));
        self.own_reaches.fill(None);

        let utility = traverse(self.game, &profile, &mut self.deltas, &mut self.own_reaches)?;
        for (old, delta) in self
            .regrets
            .iter()
            .flatten()
            .zip(self.deltas.iter().flatten())
        {
            if !(old + delta).is_finite() {
                return Err(CfrError::Invalid("nonfinite cumulative regret update"));
            }
        }
        self.average.validate_update(&profile, &self.own_reaches)?;

        for (old, delta) in self
            .regrets
            .iter_mut()
            .flatten()
            .zip(self.deltas.iter().flatten())
        {
            *old += delta;
        }
        self.average.apply_validated(&profile, &self.own_reaches);
        self.iterations = next_iteration;
        Ok(utility)
    }
}

fn traverse(
    game: &Game,
    profile: &Profile,
    deltas: &mut [Vec<f64>],
    own_reaches: &mut [Option<f64>],
) -> Result<[f64; 3], CfrError> {
    let mut traversal = Traversal {
        game,
        profile,
        deltas,
        own_reaches,
    };
    let mut result = [0.0; 3];
    for deal in game.deals() {
        let value = traversal.visit(deal.root, deal.probability, [1.0; 3])?;
        for (expected, child) in result.iter_mut().zip(value) {
            *expected += deal.probability * child;
        }
    }
    if traversal.deltas.iter().flatten().any(|v| !v.is_finite())
        || result.iter().any(|v| !v.is_finite())
    {
        return Err(CfrError::Invalid("nonfinite full-tree result"));
    }
    Ok(result)
}

struct Traversal<'tree, 'work> {
    game: &'tree Game,
    profile: &'tree Profile,
    deltas: &'work mut [Vec<f64>],
    own_reaches: &'work mut [Option<f64>],
}

impl Traversal<'_, '_> {
    fn visit(
        &mut self,
        node: NodeId,
        chance: f64,
        reaches: [f64; 3],
    ) -> Result<[f64; 3], CfrError> {
        let game = self.game;
        let (row, children) = match game.node(node) {
            Node::Terminal(utilities) => return Ok(*utilities),
            Node::Decision { row, children } => (row, children),
        };
        let row = *row;
        let actor = game.rows()[row].key.actor;
        let policy = self.profile.row(row);
        let own_reach = reaches[actor];

        // Perfect recall: traversing different hidden deals must give the same
        // own reach for one observable information set. Never sum these copies.
        match self.own_reaches[row] {
            Some(previous) if previous != own_reach => {
                return Err(CfrError::Invalid(
                    "own reach differs within information set",
                ));
            }
            Some(_) => (),
            None => self.own_reaches[row] = Some(own_reach),
        }

        let mut value = [0.0; 3];
        let mut action_values = [0.0; MAX_ACTIONS];
        for (index, (&child, &probability)) in children.iter().zip(policy).enumerate() {
            let mut child_reaches = reaches;
            child_reaches[actor] *= probability;
            // Do not skip zero-probability actions. They still have regret.
            let child_value = self.visit(child, chance, child_reaches)?;
            action_values[index] = child_value[actor];
            for (expected, utility) in value.iter_mut().zip(child_value) {
                *expected += probability * utility;
            }
        }

        let other_reach = reaches[..game.seats()]
            .iter()
            .enumerate()
            .filter(|(seat, _)| *seat != actor)
            .map(|(_, reach)| reach)
            .product::<f64>();
        let weight = chance * other_reach;
        for (delta, action_value) in self.deltas[row].iter_mut().zip(action_values) {
            *delta += weight * (action_value - value[actor]);
        }
        Ok(value)
    }
}
