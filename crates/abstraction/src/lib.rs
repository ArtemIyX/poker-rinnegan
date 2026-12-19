//! Deterministic action and visible-card abstractions over the exact game.
#![forbid(unsafe_code)]

pub mod artifact;
pub mod cache;
mod canonical;
pub mod cluster;
pub mod corpus;
pub mod features;
mod fractions;
mod menu;
mod observation;
mod preflop;

pub use canonical::{CARD_ENCODING_VERSION, CanonicalKey};
pub use fractions::{Fraction, FractionError, RaiseAmounts};
pub use menu::{DecisionMenu, MAX_MENU_WIDTH, MenuDiagnostics, MenuDigest, MenuError, MenuId};
pub use observation::{CardIdentityError, CardInput};
pub use preflop::{PreflopClass, preflop_class};
