//! Deterministic action and visible-card abstractions over the exact game.
#![forbid(unsafe_code)]

mod fractions;
mod menu;

pub use fractions::{Fraction, FractionError, RaiseAmounts};
pub use menu::{DecisionMenu, MAX_MENU_WIDTH, MenuDiagnostics, MenuDigest, MenuError, MenuId};
