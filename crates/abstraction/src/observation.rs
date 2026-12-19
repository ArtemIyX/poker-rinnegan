//! Checked, owned visibility boundary for card encodings.

use rinnegan_cards::{Card, CardError, validate_unique};
use rinnegan_game::{Observation, Street};
use thiserror::Error;

use crate::{CanonicalKey, PreflopClass, canonical::canonicalize};

/// Errors in the construction of a visible-card input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum CardIdentityError {
    #[error("{street:?} requires {expected} board cards, got {actual}")]
    BoardLength {
        street: Street,
        expected: usize,
        actual: usize,
    },
    #[error(transparent)]
    Card(#[from] CardError),
}

/// An owned, validated private pair and public board prefix.
///
/// Contains exactly the visible information needed by the card encoder; the
/// backing array's unused slots are inaccessible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardInput {
    street: Street,
    cards: [Card; 7],
}

impl CardInput {
    /// Construct from the acting player's pair and the board visible at `street`.
    pub fn new(street: Street, hole: [Card; 2], board: &[Card]) -> Result<Self, CardIdentityError> {
        let expected = street.visible_count();
        if board.len() != expected {
            return Err(CardIdentityError::BoardLength {
                street,
                expected,
                actual: board.len(),
            });
        }

        let mut cards = [hole[0]; 7];
        cards[..2].copy_from_slice(&hole);
        let visible = &mut cards[..2 + expected];
        visible[2..].copy_from_slice(board);
        validate_unique(visible)?;
        Ok(Self { street, cards })
    }

    pub const fn street(&self) -> Street {
        self.street
    }

    pub const fn hole_cards(&self) -> [Card; 2] {
        [self.cards[0], self.cards[1]]
    }

    pub fn board(&self) -> &[Card] {
        &self.cards[2..2 + self.street.visible_count()]
    }

    /// The preflop matrix class remains available on every street.
    pub fn preflop_class(&self) -> PreflopClass {
        PreflopClass::from_validated(self.hole_cards())
    }

    /// Produce the versioned grouped suit-canonical bytes.
    pub fn canonical(&self) -> CanonicalKey {
        canonicalize(self)
    }
}

impl TryFrom<&Observation> for CardInput {
    type Error = CardIdentityError;

    /// Copy only physical cards and street from a checked game observation.
    fn try_from(observation: &Observation) -> Result<Self, Self::Error> {
        let cards = observation.cards();
        Self::new(
            observation.public().street,
            cards.hole_cards(),
            cards.board(),
        )
    }
}
