//! The 169-class, rank-ordered preflop matrix.

use rinnegan_cards::{Card, validate_unique};

use crate::CardIdentityError;

/// An index into the 13-by-13 preflop matrix, in the range 0..=168.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PreflopClass(u8);

impl PreflopClass {
    pub const COUNT: usize = 169;

    /// Row-major index, with ranks ordered deuce through ace.
    pub const fn id(self) -> u8 {
        self.0
    }

    pub(crate) fn from_validated([first, second]: [Card; 2]) -> Self {
        let low = first.rank().min(second.rank());
        let high = first.rank().max(second.rank());
        let (row, column) = if first.suit() == second.suit() {
            (high, low)
        } else {
            (low, high)
        };
        // Both ranks are in 0..=12, so the largest result is 168.
        Self(13 * row + column)
    }
}

/// Map a physically distinct hole pair to its preflop class.
pub fn preflop_class(hole: [Card; 2]) -> Result<PreflopClass, CardIdentityError> {
    validate_unique(&hole)?;
    Ok(PreflopClass::from_validated(hole))
}
