use serde::Serialize;

/// Hand categories in ascending poker strength.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[repr(u8)]
#[serde(rename_all = "snake_case")]
pub enum HandCategory {
    HighCard,
    OnePair,
    TwoPair,
    ThreeOfAKind,
    Straight,
    Flush,
    FullHouse,
    FourOfAKind,
    StraightFlush,
}

/// Total ordering by category, then lexicographic descending tie-break ranks.
/// Ranks use face values 2 through 14, with zero padding for unused slots.
/// Suits are never part of the ordering.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct HandRank {
    category: HandCategory,
    tie_break: [u8; 5],
}

impl HandRank {
    pub(crate) const fn new(category: HandCategory, tie_break: [u8; 5]) -> Self {
        Self {
            category,
            tie_break,
        }
    }

    pub const fn category(self) -> HandCategory {
        self.category
    }

    pub const fn tie_break(self) -> [u8; 5] {
        self.tie_break
    }
}
