//! External-sampling pass and exhaustive verification over complete sequences.

use std::num::NonZeroU64;

use rinnegan_cards::{Stream, StreamDomain};
use serde::Serialize;

use crate::delta::Delta;
use crate::game::validate_probability_row;
use crate::{CfrError, Game, Node, NodeId, Profile};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawKind {
    Deal,
    Opponent,
}

/// A draw chooses one positive-probability entry. A live weighted draw also
/// records its exact 53-bit fraction for deterministic diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Choice {
    pub index: usize,
    pub unit53: Option<u64>,
}

pub trait DrawSource {
    fn draw(&mut self, kind: DrawKind, probabilities: &[f64]) -> Result<Choice, CfrError>;

    fn finish(&mut self) -> Result<(), CfrError> {
        Ok(())
    }
}

pub struct SeededDraws {
    deal: Stream,
    opponent: Stream,
}

impl SeededDraws {
    pub fn new(seed: u64, pass: u64) -> Self {
        Self {
            deal: Stream::new(seed, pass, StreamDomain::Deal),
            opponent: Stream::new(seed, pass, StreamDomain::Opponent),
        }
    }
}

impl DrawSource for SeededDraws {
    fn draw(&mut self, kind: DrawKind, probabilities: &[f64]) -> Result<Choice, CfrError> {
        // Invalid rows must leave both deterministic cursors untouched.
        validate_probability_row(probabilities.iter().copied())?;
        if kind == DrawKind::Deal && probabilities.windows(2).all(|pair| pair[0] == pair[1]) {
            let bound = NonZeroU64::new(
                u64::try_from(probabilities.len())
                    .map_err(|_| CfrError::Invalid("deal count overflow"))?,
            )
            .ok_or(CfrError::Invalid("empty deal domain"))?;
            let index = usize::try_from(self.deal.bounded(bound))
                .map_err(|_| CfrError::Invalid("deal index overflow"))?;
            return Ok(Choice {
                index,
                unit53: None,
            });
        }
        let stream = match kind {
            DrawKind::Deal => &mut self.deal,
            DrawKind::Opponent => &mut self.opponent,
        };
        let unit53 = stream.next_u64() >> 11;
        let uniform = unit53 as f64 * (1.0 / 9_007_199_254_740_992.0);
        let index = choose_validated(probabilities, uniform)?;
        Ok(Choice {
            index,
            unit53: Some(unit53),
        })
    }
}

/// Half-open intervals skip zero-mass entries, including at a draw of zero.
/// Only the final positive entry may absorb row-sum rounding within tolerance.
pub fn choose_weighted(probabilities: &[f64], uniform: f64) -> Result<usize, CfrError> {
    if !(0.0..1.0).contains(&uniform) {
        return Err(CfrError::Invalid("invalid uniform draw"));
    }
    validate_probability_row(probabilities.iter().copied())?;
    choose_validated(probabilities, uniform)
}

fn choose_validated(probabilities: &[f64], uniform: f64) -> Result<usize, CfrError> {
    let mut cumulative = 0.0;
    let mut last_positive = None;
    for (index, probability) in probabilities.iter().copied().enumerate() {
        if probability > 0.0 {
            last_positive = Some(index);
            cumulative += probability;
            if uniform < cumulative {
                return Ok(index);
            }
        }
    }
    last_positive.ok_or(CfrError::Invalid("empty positive draw domain"))
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OpponentDraw {
    pub node: NodeId,
    pub row: usize,
    pub choice: Choice,
}

/// Path reach is diagnostic only. The estimator never multiplies by it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnDecision {
    pub node: NodeId,
    pub row: usize,
    pub opponent_reach: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SamplePass {
    pub traverser: usize,
    pub deal: Choice,
    pub opponents: Vec<OpponentDraw>,
    pub own: Vec<OwnDecision>,
    pub utility: f64,
    pub delta: Delta,
    /// Product of chance and every opponent choice in traversal order,
    /// including choices in distinct branches of the traverser.
    pub trace_mass: f64,
}

/// Perform one pass without mutating cumulative regrets.
pub fn sample_pass(
    game: &Game,
    profile: &Profile,
    traverser: usize,
    source: &mut impl DrawSource,
) -> Result<SamplePass, CfrError> {
    profile.validate(game)?;
    if traverser >= game.seats() {
        return Err(CfrError::Invalid("traverser outside game"));
    }
    let chance: Vec<_> = game.deals().iter().map(|deal| deal.probability).collect();
    let deal = source.draw(DrawKind::Deal, &chance)?;
    let mass = positive_probability(&chance, deal)?;
    let mut walk = Walk {
        game,
        profile,
        traverser,
        source,
        delta: Delta::zero(game),
        opponents: Vec::new(),
        own: Vec::new(),
        trace_mass: mass,
    };
    let utility = walk.visit(game.deals()[deal.index].root, 1.0)?;
    walk.source.finish()?;
    walk.delta.validate(game)?;
    if !utility.is_finite() || !walk.trace_mass.is_finite() {
        return Err(CfrError::Invalid("nonfinite sampled pass"));
    }
    Ok(SamplePass {
        traverser,
        deal,
        opponents: walk.opponents,
        own: walk.own,
        utility,
        delta: walk.delta,
        trace_mass: walk.trace_mass,
    })
}

fn positive_probability(probabilities: &[f64], choice: Choice) -> Result<f64, CfrError> {
    let probability = probabilities
        .get(choice.index)
        .copied()
        .filter(|value| *value > 0.0)
        .ok_or(CfrError::Invalid(
            "draw outside positive probability domain",
        ))?;
    if let Some(unit53) = choice.unit53
        && (unit53 >= (1_u64 << 53)
            || choose_weighted(probabilities, unit53 as f64 / 9_007_199_254_740_992.0)?
                != choice.index)
    {
        return Err(CfrError::Invalid(
            "draw fraction disagrees with selected action",
        ));
    }
    Ok(probability)
}

struct Walk<'game, 'source, S> {
    game: &'game Game,
    profile: &'game Profile,
    traverser: usize,
    source: &'source mut S,
    delta: Delta,
    opponents: Vec<OpponentDraw>,
    own: Vec<OwnDecision>,
    trace_mass: f64,
}

impl<S: DrawSource> Walk<'_, '_, S> {
    fn visit(&mut self, id: NodeId, opponent_reach: f64) -> Result<f64, CfrError> {
        let game = self.game;
        let profile = self.profile;
        let value = match game.node(id) {
            Node::Terminal(utilities) => utilities[self.traverser],
            Node::Decision { row, children } => {
                let row = *row;
                let actor = game.rows()[row].key.actor;
                let probabilities = profile.row(row);
                if actor == self.traverser {
                    // Evaluate every own action, even when its policy probability is zero.
                    self.own.push(OwnDecision {
                        node: id,
                        row,
                        opponent_reach,
                    });
                    // A validated row has at most the five distinct Action variants.
                    let mut action_values = [0.0; 5];
                    let mut node_value = 0.0;
                    for (action, (&child, &probability)) in
                        children.iter().zip(probabilities).enumerate()
                    {
                        let action_value = self.visit(child, opponent_reach)?;
                        node_value += probability * action_value;
                        action_values[action] = action_value;
                    }
                    if !node_value.is_finite() {
                        return Err(CfrError::Invalid("nonfinite sampled node value"));
                    }
                    for (action, action_value) in
                        action_values.into_iter().take(children.len()).enumerate()
                    {
                        // Opponent/chance reach already determines the sampling likelihood.
                        let conditional_advantage = action_value - node_value;
                        self.delta.add(row, action, conditional_advantage)?;
                    }
                    node_value
                } else {
                    // Every visited opponent node consumes one draw, even a deterministic row.
                    let choice = self.source.draw(DrawKind::Opponent, probabilities)?;
                    let probability = positive_probability(probabilities, choice)?;
                    self.trace_mass *= probability;
                    self.opponents.push(OpponentDraw {
                        node: id,
                        row,
                        choice,
                    });
                    self.visit(children[choice.index], opponent_reach * probability)?
                }
            }
        };
        if !value.is_finite() {
            return Err(CfrError::Invalid("nonfinite sampled continuation"));
        }
        Ok(value)
    }
}

/// Replays a scripted sequence of categorical choices. Its first entry is the
/// deal index. Every later entry corresponds to an opponent node.
pub struct ScriptedDraws<'prefix> {
    prefix: &'prefix [usize],
    position: usize,
    next: Option<Vec<usize>>,
}

impl<'prefix> ScriptedDraws<'prefix> {
    pub fn new(prefix: &'prefix [usize]) -> Self {
        Self {
            prefix,
            position: 0,
            next: None,
        }
    }
}

impl DrawSource for ScriptedDraws<'_> {
    fn draw(&mut self, _kind: DrawKind, probabilities: &[f64]) -> Result<Choice, CfrError> {
        validate_probability_row(probabilities.iter().copied())?;
        let Some(&index) = self.prefix.get(self.position) else {
            self.next = Some(
                probabilities
                    .iter()
                    .enumerate()
                    .filter_map(|(index, probability)| (*probability > 0.0).then_some(index))
                    .collect(),
            );
            return Err(CfrError::Invalid("script requires another draw"));
        };
        let choice = Choice {
            index,
            unit53: None,
        };
        positive_probability(probabilities, choice)?;
        self.position += 1;
        Ok(choice)
    }

    fn finish(&mut self) -> Result<(), CfrError> {
        if self.position != self.prefix.len() {
            return Err(CfrError::Invalid("unused scripted draws"));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct Enumeration {
    pub traverser: usize,
    pub mass: f64,
    pub expectation: Delta,
    pub traces: Vec<SamplePass>,
}

// Bound retained evidence and repeated traversal work with a shared budget of
// graph nodes, row/action entries, and copied prefix entries. Each attempt is
// charged for the entire game domain, conservatively bounding its potential
// delta and trace size. Branch copies are charged before allocation.
const MAX_ENUMERATION_UNITS: usize = 262_144;

fn charge_budget(remaining: &mut usize, units: usize) -> Result<(), CfrError> {
    *remaining = remaining.checked_sub(units).ok_or(CfrError::Invalid(
        "verification enumeration budget exceeded",
    ))?;
    Ok(())
}

/// Enumerate prefixes in ascending draw order, replaying a prefix until the
/// next pending draw is exposed. This handles conditional sibling draws
/// without assuming that a sampled hand follows only one terminal history.
///
/// Verification only, for small fixtures: a fixed 262,144-unit allocation/work
/// budget includes graph nodes, row/action entries, and queued draw prefixes.
/// Larger enumerations fail without returning partial expectations or traces.
pub fn enumerate(
    game: &Game,
    profile: &Profile,
    traverser: usize,
) -> Result<Enumeration, CfrError> {
    enumerate_with_limit(game, profile, traverser, MAX_ENUMERATION_UNITS)
}

fn enumerate_with_limit(
    game: &Game,
    profile: &Profile,
    traverser: usize,
    mut remaining: usize,
) -> Result<Enumeration, CfrError> {
    let row_units = game.rows().iter().fold(0_usize, |units, row| {
        units.saturating_add(1).saturating_add(row.actions.len())
    });
    let per_attempt = game
        .node_count()
        .saturating_add(row_units)
        .saturating_add(1);
    // Initial expectation and frontier accounting precedes allocation.
    charge_budget(&mut remaining, row_units.saturating_add(1))?;
    let mut frontier = vec![Vec::new()];
    let mut result = Enumeration {
        traverser,
        mass: 0.0,
        expectation: Delta::zero(game),
        traces: Vec::new(),
    };
    while let Some(prefix) = frontier.pop() {
        charge_budget(&mut remaining, per_attempt)?;
        let mut source = ScriptedDraws::new(&prefix);
        match sample_pass(game, profile, traverser, &mut source) {
            Ok(pass) => {
                result.mass += pass.trace_mass;
                result
                    .expectation
                    .accumulate(&pass.delta, pass.trace_mass)?;
                result.traces.push(pass);
            }
            Err(error) => {
                let Some(next) = source.next else {
                    return Err(error);
                };
                if next.is_empty() {
                    return Err(CfrError::Invalid("empty enumeration branch"));
                }
                let branch_units = prefix.len().saturating_add(2).saturating_mul(next.len());
                charge_budget(&mut remaining, branch_units)?;
                for index in next.into_iter().rev() {
                    let mut branch = prefix.clone();
                    branch.push(index);
                    frontier.push(branch);
                }
            }
        }
    }
    if (result.mass - 1.0).abs() > 1e-12 {
        return Err(CfrError::Invalid("enumerated trace mass is not one"));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kuhn;

    #[test]
    fn bounded_verification_enumeration_rejects_work_and_frontier_overflow() {
        let game = kuhn::game().unwrap();
        let profile = Profile::uniform(&game);
        let row_units: usize = game.rows().iter().map(|row| 1 + row.actions.len()).sum();
        let first_attempt = row_units + 1 + game.node_count() + row_units + 1;
        for limit in [0, first_attempt - 1, first_attempt] {
            let error = enumerate_with_limit(&game, &profile, 0, limit).unwrap_err();
            assert_eq!(
                error,
                CfrError::Invalid("verification enumeration budget exceeded")
            );
        }
        let complete = enumerate(&game, &profile, 0).unwrap();
        assert!((complete.mass - 1.0).abs() <= 1e-12);
    }
}
