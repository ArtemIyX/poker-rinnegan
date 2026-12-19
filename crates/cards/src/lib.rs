//! Deterministic card dealing and reference hand evaluation.

mod card;
mod deck;
mod evaluate;
mod identity;
mod rank;
mod stream;

pub use card::{Card, CardError, SeatIndex, validate_unique};
pub use deck::{Deal, Deck, RevealStage, deal};
pub use evaluate::{best_seven, best_seven_direct, rank_five};
pub use identity::{CHANCE_IDENTITY, ChanceIdentity};
pub use rank::{HandCategory, HandRank};
pub use stream::{Stream, StreamDomain};
