//! Exact own-reach-weighted average strategy.

use crate::{CfrError, Game, Profile};

/// Accumulates one own-reach weight per information set and iteration.
///
/// An undefined row has zero denominator. Evaluating it uses a uniform policy.
#[derive(Debug)]
pub struct ReachAverage<'game> {
    game: &'game Game,
    numerators: Vec<Vec<f64>>,
    denominators: Vec<f64>,
}

impl<'game> ReachAverage<'game> {
    pub fn new(game: &'game Game) -> Self {
        Self {
            game,
            numerators: game
                .rows()
                .iter()
                .map(|row| vec![0.0; row.actions.len()])
                .collect(),
            denominators: vec![0.0; game.rows().len()],
        }
    }

    pub fn denominators(&self) -> &[f64] {
        &self.denominators
    }

    pub fn numerators(&self) -> &[Vec<f64>] {
        &self.numerators
    }

    /// The exact average row, or None if the player never reached this set.
    pub fn row(&self, index: usize) -> Option<Vec<f64>> {
        let denominator = *self.denominators.get(index)?;
        if denominator == 0.0 {
            return None;
        }
        Some(
            self.numerators[index]
                .iter()
                .map(|value| value / denominator)
                .collect(),
        )
    }

    /// Convert to a profile, substituting uniform probabilities for undefined rows.
    pub fn profile(&self) -> Result<Profile, CfrError> {
        let rows = self
            .game
            .rows()
            .iter()
            .enumerate()
            .map(|(index, row)| {
                self.row(index)
                    .unwrap_or_else(|| vec![1.0 / row.actions.len() as f64; row.actions.len()])
            })
            .collect();
        Profile::new(self.game, rows)
    }

    // Validate all arithmetic before either the average or regrets is committed.
    pub(crate) fn validate_update(
        &self,
        profile: &Profile,
        reaches: &[Option<f64>],
    ) -> Result<(), CfrError> {
        for (index, reach) in reaches.iter().enumerate() {
            let reach = reach.ok_or(CfrError::Invalid("information set not traversed"))?;
            if !reach.is_finite()
                || !(0.0..=1.0).contains(&reach)
                || !(self.denominators[index] + reach).is_finite()
            {
                return Err(CfrError::Invalid("invalid average reach update"));
            }
            for (sum, probability) in self.numerators[index].iter().zip(profile.row(index)) {
                if !(sum + reach * probability).is_finite() {
                    return Err(CfrError::Invalid("nonfinite average numerator update"));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn apply_validated(&mut self, profile: &Profile, reaches: &[Option<f64>]) {
        for (index, reach) in reaches.iter().enumerate() {
            // The complete reach vector was validated before the transaction.
            let reach = reach.expect("validated own reach");
            self.denominators[index] += reach;
            for (sum, probability) in self.numerators[index].iter_mut().zip(profile.row(index)) {
                *sum += reach * probability;
            }
        }
    }
}
