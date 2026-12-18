use std::num::NonZeroU64;

use crate::card::cards_from_ids;
use crate::{Card, CardError, SeatIndex, Stream, StreamDomain};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevealStage {
    Preflop,
    Flop,
    Turn,
    River,
}

impl RevealStage {
    pub const fn visible_count(self) -> usize {
        match self {
            Self::Preflop => 0,
            Self::Flop => 3,
            Self::Turn => 4,
            Self::River => 5,
        }
    }
}

/// A complete permutation of the fifty-two physical cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deck([Card; 52]);

impl Deck {
    pub fn from_ids(ids: [u8; 52]) -> Result<Self, CardError> {
        Ok(Self(cards_from_ids(ids)?))
    }

    pub fn shuffled(seed: u64, pass: u64) -> Self {
        let ids = std::array::from_fn(|i| i as u8);
        let mut deck = Self::from_ids(ids).expect("canonical deck contains each card exactly once");
        let mut stream = Stream::new(seed, pass, StreamDomain::Deal);
        for i in (1..52).rev() {
            let bound = NonZeroU64::new(i as u64 + 1).expect("shuffle bound is positive");
            let j = stream.bounded(bound) as usize;
            deck.0.swap(i, j);
        }
        deck
    }

    pub fn ids(&self) -> [u8; 52] {
        self.0.map(Card::id)
    }

    /// Presample the entire runout. Folded players' cards never rejoin the deck.
    pub fn deal(&self) -> Deal {
        // Seat 0 is BTN, seat 1 SB. Each round starts at SB.
        let holes = std::array::from_fn(|seat| {
            let position = (seat + 5) % 6;
            [self.0[position], self.0[6 + position]]
        });
        let board = std::array::from_fn(|i| self.0[12 + i]);
        Deal { holes, board }
    }
}

/// A complete private deal. Trusted chance/evaluation code owns this value.
#[derive(Clone, PartialEq, Eq)]
pub struct Deal {
    holes: [[Card; 2]; 6],
    board: [Card; 5],
}

impl Deal {
    pub fn from_ids(holes: [[u8; 2]; 6], board: [u8; 5]) -> Result<Self, CardError> {
        let mut ids = [0; 17];
        for (seat, pair) in holes.into_iter().enumerate() {
            ids[2 * seat..2 * seat + 2].copy_from_slice(&pair);
        }
        ids[12..].copy_from_slice(&board);
        let cards = cards_from_ids(ids)?;
        Ok(Self {
            holes: std::array::from_fn(|seat| [cards[2 * seat], cards[2 * seat + 1]]),
            board: std::array::from_fn(|i| cards[12 + i]),
        })
    }

    pub fn hole_cards(&self, seat: SeatIndex) -> [Card; 2] {
        self.holes[seat.index()]
    }

    pub fn board(&self) -> [Card; 5] {
        self.board
    }

    pub fn visible_board(&self, stage: RevealStage) -> &[Card] {
        &self.board[..stage.visible_count()]
    }

    /// Private fixture bytes: BTN through CO, then ordered board.
    pub fn canonical_bytes(&self) -> [u8; 17] {
        let mut bytes = [0; 17];
        for (seat, pair) in self.holes.iter().enumerate() {
            bytes[2 * seat..2 * seat + 2].copy_from_slice(&pair.map(Card::id));
        }
        bytes[12..].copy_from_slice(&self.board.map(Card::id));
        bytes
    }
}

pub fn deal(seed: u64, pass: u64) -> Deal {
    Deck::shuffled(seed, pass).deal()
}
