//! Versioned, allocation-free grouped suit canonicalization.

use rinnegan_cards::Card;

use crate::CardInput;

/// The encoding version byte for grouped visible cards.
pub const CARD_ENCODING_VERSION: u8 = 1;

const MAX_KEY_LEN: usize = 12;

// All permutations of four suits. A single permutation renames the entire
// observation, preserving every shared-suit relationship.
const SUIT_PERMUTATIONS: [[u8; 4]; 24] = [
    [0, 1, 2, 3],
    [0, 1, 3, 2],
    [0, 2, 1, 3],
    [0, 2, 3, 1],
    [0, 3, 1, 2],
    [0, 3, 2, 1],
    [1, 0, 2, 3],
    [1, 0, 3, 2],
    [1, 2, 0, 3],
    [1, 2, 3, 0],
    [1, 3, 0, 2],
    [1, 3, 2, 0],
    [2, 0, 1, 3],
    [2, 0, 3, 1],
    [2, 1, 0, 3],
    [2, 1, 3, 0],
    [2, 3, 0, 1],
    [2, 3, 1, 0],
    [3, 0, 1, 2],
    [3, 0, 2, 1],
    [3, 1, 0, 2],
    [3, 1, 2, 0],
    [3, 2, 0, 1],
    [3, 2, 1, 0],
];

/// Version 1 key: version byte, then length-prefixed hole, flop, turn, river.
///
/// Every key is initialized by canonicalization. Persist or hash only
/// `as_bytes()`, and qualify future bucket caches with artifact identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalKey {
    bytes: [u8; MAX_KEY_LEN],
    len: u8,
}

impl CanonicalKey {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

fn rename(card: Card, permutation: &[u8; 4]) -> u8 {
    4 * card.rank() + permutation[usize::from(card.suit())]
}

pub(crate) fn canonicalize(input: &CardInput) -> CanonicalKey {
    let board = input.board();
    let [first, second] = input.hole_cards();
    let flop_len = board.len().min(3);
    let len = match input.street() {
        rinnegan_game::Street::Preflop => 7,
        rinnegan_game::Street::Flop => 10,
        rinnegan_game::Street::Turn => 11,
        rinnegan_game::Street::River => 12,
    };

    let mut best = [u8::MAX; MAX_KEY_LEN];
    for permutation in &SUIT_PERMUTATIONS {
        let mut candidate = [0; MAX_KEY_LEN];
        candidate[0] = CARD_ENCODING_VERSION;
        candidate[1] = 2;
        candidate[2] = rename(first, permutation);
        candidate[3] = rename(second, permutation);
        candidate[2..4].sort_unstable();
        if flop_len == 3 {
            candidate[4] = 3;
            for (slot, &card) in candidate[5..8].iter_mut().zip(&board[..3]) {
                *slot = rename(card, permutation);
            }
            candidate[5..8].sort_unstable();
        }
        // Unrevealed groups retain zero lengths. Singleton groups preserve
        // their reveal order, including when both are present.
        if let Some(&turn) = board.get(3) {
            candidate[8] = 1;
            candidate[9] = rename(turn, permutation);
        }
        if let Some(&river) = board.get(4) {
            candidate[10] = 1;
            candidate[11] = rename(river, permutation);
        }
        // All candidates have the same encoded length and identical trailing
        // zeros, so comparing the entire fixed arrays is equivalent to
        // comparing their encoded prefixes.
        best = best.min(candidate);
    }
    CanonicalKey { bytes: best, len }
}
