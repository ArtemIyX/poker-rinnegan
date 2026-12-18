use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum CardError {
    #[error("invalid physical card ID {0}; expected 0..52")]
    InvalidCard(u8),
    #[error("duplicate physical card ID {0}")]
    DuplicateCard(u8),
    #[error("invalid seat index {0}; expected 0..6")]
    InvalidSeat(u8),
}

/// A physical card, encoded as four times rank (deuce to ace) plus suit (C/D/H/S).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Card(u8);

impl TryFrom<u8> for Card {
    type Error = CardError;

    fn try_from(id: u8) -> Result<Self, Self::Error> {
        if id < 52 {
            Ok(Self(id))
        } else {
            Err(CardError::InvalidCard(id))
        }
    }
}

impl From<Card> for u8 {
    fn from(card: Card) -> Self {
        card.id()
    }
}

impl Card {
    pub const fn id(self) -> u8 {
        self.0
    }

    pub const fn rank(self) -> u8 {
        self.0 / 4
    }

    pub const fn suit(self) -> u8 {
        self.0 % 4
    }
}

/// Validate physical uniqueness before admitting a hand, deck or deal.
pub fn validate_unique(cards: &[Card]) -> Result<(), CardError> {
    let mut occupied = 0_u64;
    for &card in cards {
        // The fallible Card constructor guarantees that the shift is in range.
        let bit = 1_u64 << card.id();
        if occupied & bit != 0 {
            return Err(CardError::DuplicateCard(card.id()));
        }
        occupied |= bit;
    }
    Ok(())
}

pub(crate) fn cards_from_ids<const N: usize>(ids: [u8; N]) -> Result<[Card; N], CardError> {
    let mut cards = [Card(0); N];
    for (card, id) in cards.iter_mut().zip(ids) {
        *card = Card::try_from(id)?;
    }
    validate_unique(&cards)?;
    Ok(cards)
}

/// Checked index into the six-seat, button-relative deal order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeatIndex(u8);

impl TryFrom<u8> for SeatIndex {
    type Error = CardError;

    fn try_from(index: u8) -> Result<Self, Self::Error> {
        if index < 6 {
            Ok(Self(index))
        } else {
            Err(CardError::InvalidSeat(index))
        }
    }
}

impl SeatIndex {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}
