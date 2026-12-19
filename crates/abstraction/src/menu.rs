//! Versioned betting-menu definitions and canonical ordering.

use std::{fmt, sync::LazyLock};

use rinnegan_game::{
    Action, ActionError, Chips, LegalActions, PublicEvent, PublicState, Seat, Street, legal_actions,
};
use thiserror::Error;

use crate::{Fraction, FractionError};

/// Largest possible number of actions in either v1 menu.
pub const MAX_MENU_WIDTH: usize = 5;
const MAX_NOMINAL: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuId {
    SmallV1,
    WideV1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuDigest([u8; 32]);

impl MenuDigest {
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Construct a digest from an existing serialized identity.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for MenuDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&blake3::Hash::from_bytes(self.0), formatter)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum MenuError {
    #[error("unknown menu name: {0}")]
    UnknownMenu(String),
    #[error(transparent)]
    Exact(#[from] ActionError),
    #[error(transparent)]
    Fraction(#[from] FractionError),
    #[error("decision menu is empty")]
    Empty,
    #[error("decision menu contains an illegal action: {0:?}")]
    IllegalAction(Action),
    #[error("decision menu exceeded its bounded capacity")]
    Capacity,
    #[error(
        "menu digest mismatch: expected {expected}, reconstructed {actual}; actions {actions:?}"
    )]
    DigestMismatch {
        expected: MenuDigest,
        actual: MenuDigest,
        actions: Vec<Action>,
    },
    #[error("action ordinal {ordinal} is out of bounds; actions {actions:?}")]
    InvalidOrdinal {
        ordinal: usize,
        actions: Vec<Action>,
    },
}

/// Counters and raw ordinary candidate totals for a single decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuDiagnostics {
    pub nominal_totals: [Option<Chips>; MAX_NOMINAL],
    pub below_minimum: u8,
    pub above_maximum: u8,
    pub duplicates: u8,
}

/// Exact ordered actions and the versioned policy identity used to generate them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionMenu {
    digest: MenuDigest,
    actions: [Action; MAX_MENU_WIDTH],
    len: usize,
    diagnostics: MenuDiagnostics,
}

impl DecisionMenu {
    pub fn actions(&self) -> &[Action] {
        &self.actions[..self.len]
    }

    pub const fn digest(&self) -> MenuDigest {
        self.digest
    }

    pub const fn diagnostics(&self) -> &MenuDiagnostics {
        &self.diagnostics
    }

    pub const fn is_forced(&self) -> bool {
        self.len == 1
    }

    /// Verify the policy identity before resolving an ordinal in this ordered state.
    pub fn resolve(
        &self,
        expected_digest: MenuDigest,
        ordinal: usize,
    ) -> Result<Action, MenuError> {
        if expected_digest != self.digest {
            return Err(MenuError::DigestMismatch {
                expected: expected_digest,
                actual: self.digest,
                actions: self.actions().to_vec(),
            });
        }
        self.actions()
            .get(ordinal)
            .copied()
            .ok_or_else(|| MenuError::InvalidOrdinal {
                ordinal,
                actions: self.actions().to_vec(),
            })
    }

    fn push(&mut self, legal: LegalActions, action: Action) -> Result<(), MenuError> {
        if !legal.contains(action) {
            return Err(MenuError::IllegalAction(action));
        }
        *self.actions.get_mut(self.len).ok_or(MenuError::Capacity)? = action;
        self.len += 1;
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Candidate {
    Fixed(u64),
    Pot(Fraction),
}

impl Candidate {
    fn append_bytes(self, bytes: &mut Vec<u8>) {
        match self {
            Self::Fixed(total) => {
                bytes.push(0);
                bytes.extend_from_slice(&total.to_le_bytes());
            }
            Self::Pot(fraction) => {
                bytes.push(1);
                bytes.extend_from_slice(&fraction.numerator().to_le_bytes());
                bytes.extend_from_slice(&fraction.denominator().to_le_bytes());
            }
        }
    }

    fn total(self, pot: Chips, paid: Chips, price: Chips) -> Result<Chips, FractionError> {
        match self {
            Self::Fixed(total) => Ok(Chips::new(total)),
            Self::Pot(fraction) => Ok(fraction.raise_amounts(pot, paid, price)?.raise_to),
        }
    }
}

use Candidate::{Fixed, Pot};

// Rows: preflop stages 0,1,2,3+ then postflop stages 0,1,2+.
// Ungiven ordinary candidates in capped stages are represented by empty rows.
const SMALL: [&[Candidate]; 7] = [
    &[Fixed(250)],
    &[Pot(Fraction::POT)],
    &[],
    &[],
    &[Pot(Fraction::HALF)],
    &[Pot(Fraction::POT)],
    &[],
];
const WIDE: [&[Candidate]; 7] = [
    &[Fixed(250), Fixed(300)],
    &[Pot(Fraction::THREE_QUARTERS), Pot(Fraction::POT)],
    &[Pot(Fraction::POT)],
    &[],
    &[Pot(Fraction::HALF), Pot(Fraction::POT)],
    &[Pot(Fraction::POT)],
    &[],
];

static SMALL_DIGEST: LazyLock<MenuDigest> = LazyLock::new(|| MenuId::SmallV1.compute_digest());
static WIDE_DIGEST: LazyLock<MenuDigest> = LazyLock::new(|| MenuId::WideV1.compute_digest());

impl MenuId {
    pub const fn name(self) -> &'static str {
        match self {
            Self::SmallV1 => "M-small-v1",
            Self::WideV1 => "M-wide-v1",
        }
    }

    pub fn parse(name: &str) -> Result<Self, MenuError> {
        match name {
            "M-small-v1" => Ok(Self::SmallV1),
            "M-wide-v1" => Ok(Self::WideV1),
            _ => Err(MenuError::UnknownMenu(name.to_owned())),
        }
    }

    const fn rows(self) -> [&'static [Candidate]; 7] {
        match self {
            Self::SmallV1 => SMALL,
            Self::WideV1 => WIDE,
        }
    }

    /// Explicit semantic encoding. The version and policy tags are frozen in
    /// the abstraction-v1 contract; candidate rows use integer values only.
    pub fn canonical_bytes(self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(256);
        bytes.extend_from_slice(b"rinnegan-action-menu\0");
        bytes.push(1); // Encoding version.
        // Fixed names are ten and nine ASCII bytes, respectively.
        bytes.extend_from_slice(self.name().as_bytes());
        bytes.push(0);
        // Tags for stage counting, cap, jam, rounding and output ordering.
        bytes.extend_from_slice(&[1, 1, 1, 1, 1]);
        for row in self.rows() {
            bytes.push(u8::try_from(row.len()).expect("v1 row contains at most two candidates"));
            for &candidate in row {
                candidate.append_bytes(&mut bytes);
            }
        }
        bytes
    }

    fn compute_digest(self) -> MenuDigest {
        MenuDigest(*blake3::hash(&self.canonical_bytes()).as_bytes())
    }

    pub fn digest(self) -> MenuDigest {
        match self {
            Self::SmallV1 => *SMALL_DIGEST,
            Self::WideV1 => *WIDE_DIGEST,
        }
    }

    /// Derive the number of voluntary price increases on the current street
    /// from public history. Short all-in increases also consume a stage.
    pub fn generate(self, state: &PublicState, actor: Seat) -> Result<DecisionMenu, MenuError> {
        let snapshot = state.snapshot();
        let increases = snapshot.history.iter().rev()
            .take_while(|event| matches!(event, PublicEvent::Action(action) if action.street == snapshot.street))
            .filter(|event| matches!(event, PublicEvent::Action(action) if matches!(action.action, Action::RaiseTo(_))))
            .count();
        self.generate_with_stage(state, actor, increases)
    }

    /// Explicit stage for isolated synthetic round fixtures whose history does
    /// not contain earlier wagers. Production callers should use generate.
    pub fn generate_with_stage(
        self,
        state: &PublicState,
        actor: Seat,
        increases: usize,
    ) -> Result<DecisionMenu, MenuError> {
        let legal = legal_actions(state, actor)?;
        let snapshot = state.snapshot();
        let row = match snapshot.street {
            Street::Preflop => increases.min(3),
            Street::Flop | Street::Turn | Street::River => 4 + increases.min(2),
        };
        self.normalize(
            legal,
            self.rows()[row],
            snapshot.pot,
            snapshot.street_paid[actor.index()],
            snapshot.price,
        )
    }

    fn normalize(
        self,
        legal: LegalActions,
        candidates: &[Candidate],
        pot: Chips,
        paid: Chips,
        price: Chips,
    ) -> Result<DecisionMenu, MenuError> {
        let mut result = DecisionMenu {
            digest: self.digest(),
            actions: [Action::Fold; MAX_MENU_WIDTH],
            len: 0,
            diagnostics: MenuDiagnostics::default(),
        };
        for action in [Action::Fold, Action::Check, Action::Call] {
            if legal.contains(action) {
                result.push(legal, action)?;
            }
        }

        if legal.can_raise {
            let mut raises = [Chips::ZERO; MAX_NOMINAL + 1];
            let mut raise_count = 0;
            for (index, candidate) in candidates.iter().enumerate() {
                let total = candidate.total(pot, paid, price)?;
                result.diagnostics.nominal_totals[index] = Some(total);
                if total < legal.min_full_raise_to {
                    result.diagnostics.below_minimum += 1;
                } else if total > legal.max_raise_to {
                    result.diagnostics.above_maximum += 1;
                } else {
                    raises[raise_count] = total;
                    raise_count += 1;
                }
            }
            // Jam is independent of nominal bounds and remains after the cap.
            raises[raise_count] = legal.max_raise_to;
            raise_count += 1;
            let raises = &mut raises[..raise_count];
            raises.sort_unstable();
            let mut previous = None;
            for &total in raises.iter() {
                if previous == Some(total) {
                    result.diagnostics.duplicates += 1;
                } else {
                    result.push(legal, Action::RaiseTo(total))?;
                    previous = Some(total);
                }
            }
        }

        if result.actions().is_empty() {
            return Err(MenuError::Empty);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forced_and_empty_descriptors() {
        // Current six-seat accounting never leaves a matched, sole actionable
        // player as a decision. Exercise normalization with a synthetic
        // descriptor to pin the generic forced-node and empty-menu behavior.
        let mut legal = LegalActions {
            can_fold: false,
            can_check: true,
            can_call: false,
            call_amount: Chips::ZERO,
            min_full_raise_to: Chips::new(100),
            max_raise_to: Chips::ZERO,
            can_raise: false,
            can_short_all_in: false,
            reopen: false,
        };
        let menu = MenuId::SmallV1;
        let normalize = |legal| menu.normalize(legal, &[], Chips::ZERO, Chips::ZERO, Chips::ZERO);
        let forced = normalize(legal).unwrap();
        assert!(forced.is_forced());
        assert_eq!(forced.resolve(menu.digest(), 0).unwrap(), Action::Check);
        legal.can_check = false;
        assert_eq!(normalize(legal), Err(MenuError::Empty));
    }

    #[test]
    fn equivalent_fraction_encoding() {
        let mut first = Vec::new();
        let mut second = Vec::new();
        Pot(Fraction::new(2, 4).unwrap()).append_bytes(&mut first);
        Pot(Fraction::HALF).append_bytes(&mut second);
        assert_eq!(first, second);
    }
}
