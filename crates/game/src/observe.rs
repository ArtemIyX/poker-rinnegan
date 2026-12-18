use rinnegan_cards::{Card, CardError, Deal, RevealStage, SeatIndex};
use serde::Serialize;
use thiserror::Error;

use crate::{PublicState, Seat, Snapshot, Street};

/// Owned card information visible to one seat at a particular reveal stage.
/// The private fields can only be populated by the projection constructor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VisibleCards {
    seat: Seat,
    hole_cards: [Card; 2],
    board: Vec<Card>,
}

impl VisibleCards {
    pub const fn seat(&self) -> Seat {
        self.seat
    }

    pub const fn hole_cards(&self) -> [Card; 2] {
        self.hole_cards
    }

    pub fn board(&self) -> &[Card] {
        &self.board
    }
}

/// Policy-facing view of the current acting seat. No hidden deal or RNG
/// reference survives construction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Observation {
    public: Snapshot,
    cards: VisibleCards,
}

impl Observation {
    pub const fn public(&self) -> &Snapshot {
        &self.public
    }

    pub const fn cards(&self) -> &VisibleCards {
        &self.cards
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ObservationError {
    #[error("expected actor {expected}, got {actual}")]
    WrongActor { expected: Seat, actual: Seat },
    #[error("settled hands have no acting seat")]
    Terminal,
    #[error(transparent)]
    Card(#[from] CardError),
}

/// Project a trusted deal at a checked reveal stage, for chance fixtures and
/// future traversal adapters. The caller must establish the authorized seat
/// and stage before invoking this boundary.
pub fn observe_cards(
    deal: &Deal,
    seat: Seat,
    stage: RevealStage,
) -> Result<VisibleCards, ObservationError> {
    // The existing six-seat game map guarantees an index in 0..6.
    let index = SeatIndex::try_from(seat.index() as u8)?;
    Ok(VisibleCards {
        seat,
        hole_cards: deal.hole_cards(index),
        board: deal.visible_board(stage).to_vec(),
    })
}

/// Build the acting seat's observation from authoritative game state. The
/// current game is a preflop-only walk, so no caller-supplied reveal stage
/// can expose a future board.
pub fn observe_actor(
    state: &PublicState,
    deal: &Deal,
    actor: Seat,
) -> Result<Observation, ObservationError> {
    let snapshot = state.snapshot();
    let expected = snapshot.phase.actor().ok_or(ObservationError::Terminal)?;
    if actor != expected {
        return Err(ObservationError::WrongActor {
            expected,
            actual: actor,
        });
    }

    let stage = match snapshot.street {
        Street::Preflop => RevealStage::Preflop,
    };
    Ok(Observation {
        public: snapshot.clone(),
        cards: observe_cards(deal, actor, stage)?,
    })
}
