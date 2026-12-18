use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{Chips, Seat, SettlementError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Fold,
    Check,
    Call,
    RaiseTo(Chips),
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ActionError {
    #[error("expected actor {expected}, got {actual}")]
    WrongActor { expected: Seat, actual: Seat },
    #[error("hand already settled")]
    Terminal,
    #[error("action is invalid in the current phase")]
    WrongPhase,
    #[error("illegal action {action:?}: {reason}")]
    IllegalAction {
        action: Action,
        reason: &'static str,
    },
    #[error("chip or sequence arithmetic overflow or underflow")]
    Arithmetic,
    #[error("state invariant failed: {0}")]
    Invariant(&'static str),
    #[error("private deal context does not match the hand")]
    ContextMismatch,
    #[error(transparent)]
    Settlement(#[from] SettlementError),
}

/// Exact, compact passive choices and raising interval for the current actor.
/// A short all-in is a single legal raise at the stack maximum below the full minimum.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LegalActions {
    pub can_fold: bool,
    pub can_check: bool,
    pub can_call: bool,
    pub call_amount: Chips,
    pub min_full_raise_to: Chips,
    pub max_raise_to: Chips,
    pub can_raise: bool,
    pub can_short_all_in: bool,
    pub reopen: bool,
}

impl LegalActions {
    pub fn contains(&self, action: Action) -> bool {
        match action {
            Action::Fold => self.can_fold,
            Action::Check => self.can_check,
            Action::Call => self.can_call,
            Action::RaiseTo(total) => {
                self.can_raise
                    && total <= self.max_raise_to
                    && (total >= self.min_full_raise_to
                        || self.can_short_all_in && total == self.max_raise_to)
            }
        }
    }
}
