//! Sequential R0 pass execution and deterministic replay.

use serde::Serialize;

use crate::delta::Regrets;
use crate::full::profile_from_regrets;
use crate::sample::{SamplePass, SeededDraws, sample_pass};
use crate::{CfrError, Game};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RecordedPass {
    pub seed: u64,
    pub pass: u64,
    pub sample: SamplePass,
}

pub struct R0 {
    seed: u64,
    next_pass: u64,
    regrets: Regrets,
}

impl R0 {
    pub fn new(game: &Game, seed: u64) -> Self {
        Self {
            seed,
            next_pass: 0,
            regrets: Regrets::new(game),
        }
    }

    pub fn regrets(&self) -> &[Vec<f64>] {
        self.regrets.rows()
    }

    pub fn next_pass(&self) -> u64 {
        self.next_pass
    }

    /// Freeze, traverse, validate and commit one target's pass.
    /// The pass counter advances only after successful commit.
    pub fn advance(&mut self, game: &Game) -> Result<RecordedPass, CfrError> {
        let pass = self.next_pass;
        let next_pass = pass
            .checked_add(1)
            .ok_or(CfrError::Invalid("R0 pass ID overflow"))?;
        let seats =
            u64::try_from(game.seats()).map_err(|_| CfrError::Invalid("seat count overflow"))?;
        let traverser =
            usize::try_from(pass % seats).map_err(|_| CfrError::Invalid("seat index overflow"))?;
        let profile = profile_from_regrets(game, self.regrets.rows())?;
        let mut source = SeededDraws::new(self.seed, pass);
        let sample = sample_pass(game, &profile, traverser, &mut source)?;
        self.regrets.commit(game, &sample.delta)?;
        self.next_pass = next_pass;
        Ok(RecordedPass {
            seed: self.seed,
            pass,
            sample,
        })
    }
}

/// Replay from zero regrets. The first mismatching trace or delta is reported
/// in canonical order, including the information key and action where present.
pub fn replay(game: &Game, seed: u64, expected: &[RecordedPass]) -> Result<R0, CfrError> {
    let mut trainer = R0::new(game, seed);
    for record in expected {
        let actual = trainer.advance(game)?;
        verify_pass(game, record, &actual)?;
    }
    Ok(trainer)
}

fn mismatch(pass: u64, detail: impl std::fmt::Display) -> CfrError {
    CfrError::InvalidDetail(format!("R0 replay diverged at pass {pass}: {detail}"))
}

fn row_action(game: &Game, row: usize, action: usize) -> String {
    game.rows().get(row).map_or_else(
        || format!("unknown information row {row} action index {action}"),
        |info| {
            let action_name = info.actions.get(action);
            format!(
                "information set {:?}, action {action_name:?} (index {action})",
                info.key
            )
        },
    )
}

fn verify_pass(
    game: &Game,
    expected: &RecordedPass,
    actual: &RecordedPass,
) -> Result<(), CfrError> {
    let pass = actual.pass;
    if expected.seed != actual.seed
        || expected.pass != pass
        || expected.sample.traverser != actual.sample.traverser
    {
        return Err(mismatch(pass, "seed, pass ID or traverser"));
    }
    if expected.sample.deal != actual.sample.deal {
        return Err(mismatch(pass, "chance deal"));
    }
    let expected_draws = &expected.sample.opponents;
    let actual_draws = &actual.sample.opponents;
    for (index, (left, right)) in expected_draws.iter().zip(actual_draws).enumerate() {
        if left != right {
            let location = row_action(game, right.row, right.choice.index);
            return Err(mismatch(
                pass,
                format_args!(
                    "opponent draw {index}, {location}, expected {:?}, actual {:?}",
                    left.choice, right.choice
                ),
            ));
        }
    }
    if expected_draws.len() != actual_draws.len() {
        let index = expected_draws.len().min(actual_draws.len());
        let draw = expected_draws
            .get(index)
            .or_else(|| actual_draws.get(index))
            .ok_or(CfrError::Invalid("missing replay draw"))?;
        return Err(mismatch(
            pass,
            format_args!(
                "opponent draw count, {}",
                row_action(game, draw.row, draw.choice.index)
            ),
        ));
    }
    expected
        .sample
        .delta
        .validate(game)
        .map_err(|error| mismatch(pass, error))?;
    actual
        .sample
        .delta
        .validate(game)
        .map_err(|error| mismatch(pass, error))?;
    for (row, (left, right)) in expected
        .sample
        .delta
        .rows()
        .iter()
        .zip(actual.sample.delta.rows())
        .enumerate()
    {
        for (action, (&expected, &actual)) in left.iter().zip(right).enumerate() {
            if expected != actual {
                return Err(mismatch(
                    pass,
                    format_args!(
                        "{}, expected {expected}, actual {actual}",
                        row_action(game, row, action)
                    ),
                ));
            }
        }
    }
    if expected.sample.own != actual.sample.own {
        let index = expected
            .sample
            .own
            .iter()
            .zip(&actual.sample.own)
            .position(|(left, right)| left != right)
            .unwrap_or(expected.sample.own.len().min(actual.sample.own.len()));
        let own = actual
            .sample
            .own
            .get(index)
            .or_else(|| expected.sample.own.get(index))
            .ok_or(CfrError::Invalid("missing replay own decision"))?;
        return Err(mismatch(
            pass,
            format_args!(
                "own decision {index}, information set {:?}",
                game.rows().get(own.row).map(|row| &row.key)
            ),
        ));
    }
    if expected.sample.utility != actual.sample.utility
        || expected.sample.trace_mass != actual.sample.trace_mass
    {
        return Err(mismatch(pass, "sampled utility or trace mass"));
    }
    Ok(())
}
