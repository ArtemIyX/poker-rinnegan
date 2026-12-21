//! Canonical visible-card equity features with bounded work and scratch memory.

use std::cmp::Ordering;

use rinnegan_cards::{
    Card, CardError, EQUITY_BATCH_LANES, EquityKernel, HandRank, PreparedBoard, Stream,
    best_seven_direct,
};
use rinnegan_game::Street;
use thiserror::Error;

use crate::{
    CanonicalKey, CardInput,
    corpus::{CorpusError, bounded, canonical_input, domain_stream},
};

pub const FEATURE_VERSION: &str = "potential-equity-v1";
pub const FEATURE_STREAM_VERSION: &str = "potential-equity-v1/canonical-equity-cha-cha12-v1";
pub const HISTOGRAM_BINS: usize = 32;
pub const FLOP_COMPLETIONS: usize = 64;
pub const OPPONENT_SAMPLES: usize = 64;
pub const LARGE_FLOP_COMPLETIONS: usize = 256;
pub const LARGE_OPPONENT_SAMPLES: usize = 256;
/// Immutable definition hashed into the artifact identity.
pub const FEATURE_DEFINITION: &str = concat!(
    "potential-equity-v1;canonical-grouped-card-v1;",
    "potential-equity-v1/canonical-equity-cha-cha12-v1;blake3-domain-seed-key;",
    "canonical-unseen-deck-ascending-id;",
    "flop-64-ordered-two-card-completions-with-replacement;",
    "turn-46-rivers-ascending-id;",
    "opponent-64-uniform-pairs-with-replacement-per-completion;",
    "cards-distinct-within-completion-and-pair;",
    "river-990-unordered-pairs-lexicographic;",
    "wins-plus-half-ties;32-equity-bins-floor-clamp-last;",
    "binary64-normalized-histogram-or-scalar-river"
);

pub fn feature_digest() -> String {
    blake3::hash(FEATURE_DEFINITION.as_bytes())
        .to_hex()
        .to_string()
}

pub const fn dimension(street: Street) -> usize {
    match street {
        Street::Preflop => 0,
        Street::Flop | Street::Turn => HISTOGRAM_BINS,
        Street::River => 1,
    }
}

#[derive(Debug, Error)]
pub enum FeatureError {
    #[error("equity features require a postflop street")]
    Preflop,
    #[error("exact river equity requires five visible board cards")]
    NotRiver,
    #[error("requested equity kernel is invalid or unsupported by CPU/OS")]
    UnsupportedKernel,
    #[error("equity must be finite and in [0, 1]")]
    InvalidEquity,
    #[error(transparent)]
    Corpus(#[from] CorpusError),
    #[error(transparent)]
    Card(#[from] CardError),
}

/// Counts from distinct legal holdings in an exhaustive enumeration, or
/// independently sampled holdings in a Monte Carlo estimate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EquityCounts {
    pub wins: u32,
    pub ties: u32,
    pub losses: u32,
}

impl EquityCounts {
    pub fn trials(self) -> u64 {
        u64::from(self.wins) + u64::from(self.ties) + u64::from(self.losses)
    }

    pub fn equity(self) -> f64 {
        (f64::from(self.wins) + 0.5 * f64::from(self.ties)) / self.trials() as f64
    }

    fn observe(&mut self, hero: HandRank, opponent: HandRank) {
        // At most C(45, 2) updates per board or one fixed sample batch.
        match hero.cmp(&opponent) {
            Ordering::Greater => self.wins += 1,
            Ordering::Equal => self.ties += 1,
            Ordering::Less => self.losses += 1,
        }
    }

    fn bin(self) -> usize {
        // Compute floor(32 * (wins + ties/2) / trials) in exact integer
        // arithmetic; this also handles exact bin boundaries.
        let twice_equity_numerator = 2 * u64::from(self.wins) + u64::from(self.ties);
        let index = HISTOGRAM_BINS as u64 * twice_equity_numerator / (2 * self.trials());
        (index as usize).min(HISTOGRAM_BINS - 1)
    }
}

pub fn equity_bin(equity: f64) -> Result<usize, FeatureError> {
    if !equity.is_finite() || !(0.0..=1.0).contains(&equity) {
        return Err(FeatureError::InvalidEquity);
    }
    Ok(((HISTOGRAM_BINS as f64 * equity).floor() as usize).min(HISTOGRAM_BINS - 1))
}

fn unseen(input: &CardInput) -> ([Card; 52], usize) {
    let occupied = input
        .hole_cards()
        .into_iter()
        .chain(input.board().iter().copied())
        .fold(0_u64, |mask, card| mask | (1 << card.id()));
    let mut deck = [input.hole_cards()[0]; 52];
    let mut len = 0;
    for id in 0..52 {
        if occupied & (1_u64 << id) == 0 {
            deck[len] = Card::try_from(id).expect("physical deck ID");
            len += 1;
        }
    }
    (deck, len)
}

/// An ordered pair drawn uniformly without replacement within the pair.
/// Consecutive draws are independent and may repeat the same pair.
fn draw_pair(stream: &mut Stream, len: usize) -> [usize; 2] {
    let first = bounded(stream, len);
    let mut second = bounded(stream, len - 1);
    if second >= first {
        second += 1;
    }
    [first, second]
}

fn completed_hand(hole: [Card; 2], board: [Card; 5]) -> [Card; 7] {
    [
        hole[0], hole[1], board[0], board[1], board[2], board[3], board[4],
    ]
}

/// Execution-only selection, checked once per process before any batch enters
/// a SIMD target-feature function. Absent selection retains the original evaluator.
pub fn selected_equity_kernel() -> Result<Option<EquityKernel>, FeatureError> {
    static KERNEL: std::sync::OnceLock<Result<Option<EquityKernel>, ()>> =
        std::sync::OnceLock::new();
    (*KERNEL.get_or_init(|| match std::env::var("RINNEGAN_EQUITY_KERNEL") {
        Ok(name) => EquityKernel::select(&name).map(Some).ok_or(()),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(()),
    }))
    .map_err(|()| FeatureError::UnsupportedKernel)
}

fn sampled_board_equity(
    hole: [Card; 2],
    board: [Card; 5],
    opponent_deck: &[Card],
    stream: &mut Stream,
    samples: usize,
    kernel: Option<EquityKernel>,
) -> Result<EquityCounts, FeatureError> {
    let hero = best_seven_direct(completed_hand(hole, board))?;
    if let Some(kernel) = kernel {
        let board = PreparedBoard::new(board)?;
        let mut counts = EquityCounts::default();
        let mut holdings = [hole; EQUITY_BATCH_LANES];
        let mut remaining = samples;
        while remaining != 0 {
            let count = remaining.min(EQUITY_BATCH_LANES);
            for holding in &mut holdings[..count] {
                let [first, second] = draw_pair(stream, opponent_deck.len());
                *holding = [opponent_deck[first], opponent_deck[second]];
            }
            for rank in &board.rank_batch(&holdings, kernel)?[..count] {
                counts.observe(hero, *rank);
            }
            remaining -= count;
        }
        return Ok(counts);
    }
    let mut hand = completed_hand(hole, board);
    let mut counts = EquityCounts::default();
    for _ in 0..samples {
        let [first, second] = draw_pair(stream, opponent_deck.len());
        hand[0] = opponent_deck[first];
        hand[1] = opponent_deck[second];
        counts.observe(hero, best_seven_direct(hand)?);
    }
    Ok(counts)
}

/// Enumerate every unordered pair from exactly 45 unseen cards. No hidden
/// opponents, future cards, seat or deal seed participate.
pub fn river_equity(input: &CardInput) -> Result<EquityCounts, FeatureError> {
    if input.street() != Street::River {
        return Err(FeatureError::NotRiver);
    }
    let board: [Card; 5] = input.board().try_into().expect("checked river input");
    let (deck, len) = unseen(input);
    let hero = best_seven_direct(completed_hand(input.hole_cards(), board))?;
    if let Some(kernel) = selected_equity_kernel()? {
        let board = PreparedBoard::new(board)?;
        let mut holdings = [input.hole_cards(); EQUITY_BATCH_LANES];
        let mut counts = EquityCounts::default();
        let mut cursor = 0;
        for first in 0..len {
            for &second in &deck[first + 1..len] {
                holdings[cursor] = [deck[first], second];
                cursor += 1;
                if cursor == EQUITY_BATCH_LANES {
                    for rank in board.rank_batch(&holdings, kernel)? {
                        counts.observe(hero, rank);
                    }
                    cursor = 0;
                }
            }
        }
        if cursor != 0 {
            for rank in &board.rank_batch(&holdings, kernel)?[..cursor] {
                counts.observe(hero, *rank);
            }
        }
        debug_assert_eq!(counts.trials(), 990);
        return Ok(counts);
    }
    let mut hand = completed_hand(input.hole_cards(), board);
    let mut counts = EquityCounts::default();
    for first in 0..len {
        hand[0] = deck[first];
        for &second in &deck[first + 1..len] {
            hand[1] = second;
            counts.observe(hero, best_seven_direct(hand)?);
        }
    }
    debug_assert_eq!(counts.trials(), 990);
    Ok(counts)
}

fn potential(
    input: &CardInput,
    seed: u64,
    key: CanonicalKey,
    large: bool,
) -> Result<Vec<f64>, FeatureError> {
    // Only the two histogram streets need sampling state.
    match input.street() {
        Street::Preflop => return Err(FeatureError::Preflop),
        Street::River => return Ok(vec![river_equity(input)?.equity()]),
        Street::Flop | Street::Turn => {}
    }
    let kernel = selected_equity_kernel()?;
    let (deck, len) = unseen(input);
    let hole = input.hole_cards();
    let mut board = [hole[0]; 5];
    board[..input.board().len()].copy_from_slice(input.board());
    // Diagnostic draws have a separate label and do not alter reference
    // feature identity or the production sample schedule.
    let label = if large {
        "potential-equity-v1/canonical-equity-cha-cha12-convergence-v1"
    } else {
        FEATURE_STREAM_VERSION
    };
    let mut stream = domain_stream(label, seed, key.as_bytes());
    let opponent_samples = if large {
        LARGE_OPPONENT_SAMPLES
    } else {
        OPPONENT_SAMPLES
    };
    let mut histogram = [0_u32; HISTOGRAM_BINS];
    let mut opponent_deck = [hole[0]; 45];

    let completions = match input.street() {
        Street::Flop => {
            let completions = if large {
                LARGE_FLOP_COMPLETIONS
            } else {
                FLOP_COMPLETIONS
            };
            for _ in 0..completions {
                let [turn, river] = draw_pair(&mut stream, len);
                board[3] = deck[turn];
                board[4] = deck[river];
                let mut opponent_len = 0;
                for (index, &card) in deck[..len].iter().enumerate() {
                    if index != turn && index != river {
                        opponent_deck[opponent_len] = card;
                        opponent_len += 1;
                    }
                }
                debug_assert_eq!(opponent_len, 45);
                let counts = sampled_board_equity(
                    hole,
                    board,
                    &opponent_deck,
                    &mut stream,
                    opponent_samples,
                    kernel,
                )?;
                histogram[counts.bin()] += 1;
            }
            completions
        }
        Street::Turn => {
            for river in 0..len {
                board[4] = deck[river];
                opponent_deck[..river].copy_from_slice(&deck[..river]);
                opponent_deck[river..].copy_from_slice(&deck[river + 1..len]);
                let counts = sampled_board_equity(
                    hole,
                    board,
                    &opponent_deck,
                    &mut stream,
                    opponent_samples,
                    kernel,
                )?;
                histogram[counts.bin()] += 1;
            }
            len
        }
        Street::Preflop | Street::River => unreachable!("checked histogram street"),
    };

    Ok(histogram
        .into_iter()
        .map(|count| f64::from(count) / completions as f64)
        .collect())
}

/// Generate the frozen postflop feature from a canonical observation.
pub fn feature(key: CanonicalKey, seed: u64) -> Result<Vec<f64>, FeatureError> {
    let input = canonical_input(key)?;
    potential(&input, seed, key, false)
}

pub fn feature_input(input: &CardInput, seed: u64) -> Result<Vec<f64>, FeatureError> {
    feature(input.canonical(), seed)
}

/// Fixed larger-sample convergence reference. Same bins and equity
/// formulas, 256 completions and 256 opponents, exact river enumeration.
pub fn feature_large(key: CanonicalKey, seed: u64) -> Result<Vec<f64>, FeatureError> {
    let input = canonical_input(key)?;
    potential(&input, seed, key, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus::build_corpus;

    #[test]
    fn batch_equity_preserves_draw_order_and_counts() {
        let card = |id| Card::try_from(id).unwrap();
        let hole = [card(0), card(7)];
        let board = [card(10), card(19), card(28), card(35), card(42)];
        let deck: Vec<_> = (0..52)
            .map(card)
            .filter(|c| !hole.contains(c) && !board.contains(c))
            .collect();
        for samples in [1, 15, 16, 17, 64, 65] {
            let mut reference = domain_stream("batch-equivalence", 17, b"recorded-pairs");
            let expected =
                sampled_board_equity(hole, board, &deck, &mut reference, samples, None).unwrap();
            for name in ["portable", "avx2", "avx512"] {
                if let Some(kernel) = EquityKernel::select(name) {
                    let mut stream = domain_stream("batch-equivalence", 17, b"recorded-pairs");
                    let actual = sampled_board_equity(
                        hole,
                        board,
                        &deck,
                        &mut stream,
                        samples,
                        Some(kernel),
                    )
                    .unwrap();
                    assert_eq!(actual, expected, "{name} {samples}");
                }
            }
        }
    }

    #[test]
    fn exact_equity_bin_boundaries() {
        for bin in 0..HISTOGRAM_BINS {
            let edge = bin as f64 / HISTOGRAM_BINS as f64;
            assert_eq!(equity_bin(edge).unwrap(), bin);
            if bin > 0 {
                assert_eq!(equity_bin(edge.next_down()).unwrap(), bin - 1);
            }
            let counts = EquityCounts {
                wins: bin as u32,
                ties: 0,
                losses: (32 - bin) as u32,
            };
            assert_eq!(counts.bin(), bin);
        }
        assert_eq!(equity_bin(0.5).unwrap(), 16);
        assert_eq!(equity_bin(1.0).unwrap(), 31);
        for invalid in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
            assert!(matches!(
                equity_bin(invalid),
                Err(FeatureError::InvalidEquity)
            ));
        }
    }

    #[test]
    fn river_equity_matches_independent_reference() {
        use rinnegan_cards::best_seven;

        let corpus = build_corpus(Street::River, 17, 4, 2).unwrap();
        for sample in corpus.training.iter().chain(&corpus.held_out) {
            let input = canonical_input(sample.key).unwrap();
            let board: [Card; 5] = input.board().try_into().unwrap();
            let hole = input.hole_cards();
            let hero = best_seven(completed_hand(hole, board)).unwrap();
            let mut expected = EquityCounts::default();
            let mut pair_ids = std::collections::BTreeSet::new();
            for first in 0..52 {
                let first = Card::try_from(first).unwrap();
                if board.contains(&first) || hole.contains(&first) {
                    continue;
                }
                for second in first.id() + 1..52 {
                    let second = Card::try_from(second).unwrap();
                    if board.contains(&second) || hole.contains(&second) {
                        continue;
                    }
                    assert!(pair_ids.insert([first, second]));
                    let opponent = best_seven(completed_hand([first, second], board)).unwrap();
                    match hero.cmp(&opponent) {
                        Ordering::Greater => expected.wins += 1,
                        Ordering::Equal => expected.ties += 1,
                        Ordering::Less => expected.losses += 1,
                    }
                }
            }
            assert_eq!(pair_ids.len(), 45 * 44 / 2);
            assert_eq!(river_equity(&input).unwrap(), expected);
            assert_eq!(feature_large(sample.key, 17).unwrap(), [expected.equity()]);
        }
    }

    #[test]
    fn features_have_street_dimension_and_mass_independent_of_corpus_order() {
        for street in [Street::Flop, Street::Turn, Street::River] {
            let corpus = build_corpus(street, 17, 4, 2).unwrap();
            let original: Vec<_> = corpus
                .training
                .iter()
                .map(|sample| feature(sample.key, 17).unwrap())
                .collect();
            for (sample, expected) in corpus.training.iter().rev().zip(original.iter().rev()) {
                let values = feature(sample.key, 17).unwrap();
                assert_eq!(&values, expected);
                assert_eq!(values.len(), dimension(street));
                assert!(
                    values
                        .iter()
                        .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
                );
                if street != Street::River {
                    assert!((values.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
                }
            }
        }
    }
}
