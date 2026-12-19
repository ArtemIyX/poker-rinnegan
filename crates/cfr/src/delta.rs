//! Ordered regret updates and transactional cumulative storage.

use std::sync::Arc;

use serde::Serialize;

use crate::{CfrError, Game, InfoRow};

/// Action entries use the immutable game's full information-set and action order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Delta {
    #[serde(skip)]
    domain: Arc<[InfoRow]>,
    rows: Vec<Vec<f64>>,
}

impl Delta {
    pub fn zero(game: &Game) -> Self {
        Self {
            domain: Arc::clone(game.domain()),
            rows: game
                .rows()
                .iter()
                .map(|row| vec![0.0; row.actions.len()])
                .collect(),
        }
    }

    /// Construct a complete, validated update, including explicit zero entries.
    pub fn from_rows(game: &Game, rows: Vec<Vec<f64>>) -> Result<Self, CfrError> {
        let delta = Self {
            domain: Arc::clone(game.domain()),
            rows,
        };
        delta.validate(game)?;
        Ok(delta)
    }

    pub fn rows(&self) -> &[Vec<f64>] {
        &self.rows
    }

    pub fn validate(&self, game: &Game) -> Result<(), CfrError> {
        if self.domain.as_ref() != game.rows()
            || self.rows.len() != game.rows().len()
            || self.rows.iter().zip(game.rows()).any(|(values, row)| {
                values.len() != row.actions.len() || values.iter().any(|value| !value.is_finite())
            })
        {
            return Err(CfrError::Invalid("invalid delta domain or numeric value"));
        }
        Ok(())
    }

    pub(crate) fn add(&mut self, row: usize, action: usize, value: f64) -> Result<(), CfrError> {
        let entry = &mut self.rows[row][action];
        let result = *entry + value;
        if !result.is_finite() {
            return Err(CfrError::Invalid("nonfinite regret update"));
        }
        *entry = result;
        Ok(())
    }

    pub(crate) fn accumulate(&mut self, other: &Self, factor: f64) -> Result<(), CfrError> {
        if self.domain != other.domain || !factor.is_finite() {
            return Err(CfrError::Invalid("incompatible weighted delta"));
        }
        for (row, entries) in other.rows.iter().enumerate() {
            for (action, value) in entries.iter().enumerate() {
                self.add(row, action, factor * value)?;
            }
        }
        Ok(())
    }
}

/// Transactional regret store. The entire pass validates before any entry is changed.
#[derive(Clone, Debug)]
pub struct Regrets {
    values: Delta,
}

impl Regrets {
    pub fn new(game: &Game) -> Self {
        Self {
            values: Delta::zero(game),
        }
    }

    pub fn rows(&self) -> &[Vec<f64>] {
        self.values.rows()
    }

    pub fn commit(&mut self, game: &Game, delta: &Delta) -> Result<(), CfrError> {
        self.values.validate(game)?;
        delta.validate(game)?;
        for (current, update) in self.rows().iter().zip(delta.rows()) {
            if current
                .iter()
                .zip(update)
                .any(|(old, change)| !(old + change).is_finite())
            {
                return Err(CfrError::Invalid("nonfinite cumulative regret"));
            }
        }
        for (current, update) in self.values.rows.iter_mut().zip(delta.rows()) {
            for (old, change) in current.iter_mut().zip(update) {
                *old += change;
            }
        }
        Ok(())
    }
}
