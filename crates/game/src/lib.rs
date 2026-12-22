//! Pure game rules and state transitions for Rinnegan.

mod action;
mod betting;
mod observe;
mod replay;
mod rules;
mod settle;
mod state;

pub use action::{Action, ActionError, LegalActions};
pub use betting::legal_actions;
pub use observe::{Observation, ObservationError, VisibleCards, observe_actor, observe_cards};
pub use replay::{
    HandTrace, HandTraceHeader, HandTraceStep, LegacyPhase, LegacySettlement, LegacySnapshot,
    ReplayError, TraceChanceIdentity, TraceHeader, TraceStep, WalkTrace, state_digest,
};
pub use rules::{Chips, RawRules, RulesError, RulesFingerprint, SEAT_COUNT, Seat, ValidatedRules};
pub use settle::{PotTier, Settlement, SettlementError, SettlementInput, settle_ledger};
pub use state::{
    ActionEvent, HandContext, Phase, PublicEvent, PublicState, RoundFixture, Snapshot, Street,
    apply, reveal_next, reveal_public, settle,
};
