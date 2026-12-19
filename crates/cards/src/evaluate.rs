use crate::{
    Card, CardError,
    rank::{HandCategory, HandRank},
    validate_unique,
};

/// Rank five distinct physical cards.
pub fn rank_five(cards: [Card; 5]) -> Result<HandRank, CardError> {
    validate_unique(&cards)?;
    Ok(rank_distinct_five(cards))
}

/// Reference seven-card ranking over all 21 five-card subsets. Validate the
/// complete input once, rather than revalidating each of its subsets.
pub fn best_seven(cards: [Card; 7]) -> Result<HandRank, CardError> {
    validate_unique(&cards)?;

    // Start with the subset that omits cards 5 and 6; enumerate the other 20.
    let mut best = rank_distinct_five([cards[0], cards[1], cards[2], cards[3], cards[4]]);
    for first_omitted in 0..5 {
        for second_omitted in first_omitted + 1..7 {
            let mut five = [cards[0]; 5];
            let mut count = 0;
            for (index, card) in cards.iter().copied().enumerate() {
                if index != first_omitted && index != second_omitted {
                    five[count] = card;
                    count += 1;
                }
            }
            best = best.max(rank_distinct_five(five));
        }
    }
    Ok(best)
}

/// Rank seven distinct cards directly, without enumerating five-card subsets.
///
/// Suitable for repeated equity comparisons. The independent subset-based
/// `best_seven` remains the reference implementation.
pub fn best_seven_direct(cards: [Card; 7]) -> Result<HandRank, CardError> {
    validate_unique(&cards)?;
    let mut counts = [0_u8; 13];
    let mut suits = [0_u16; 4];
    let mut ranks = 0_u16;
    for card in cards {
        let rank = usize::from(card.rank());
        let bit = 1_u16 << rank;
        counts[rank] += 1;
        suits[usize::from(card.suit())] |= bit;
        ranks |= bit;
    }

    // Seven cards cannot contain two suits with five distinct ranks each.
    let flush = suits.into_iter().find(|suit| suit.count_ones() >= 5);
    if let Some(high) = flush.and_then(mask_straight_high) {
        return Ok(HandRank::new(
            HandCategory::StraightFlush,
            [high, 0, 0, 0, 0],
        ));
    }

    // At most one four-of-a-kind, two triples or three pairs can occur in seven cards.
    let mut quads = 0;
    let mut trips = 0;
    let mut pairs = [0; 3];
    let mut pair_count = 0;
    for (index, count) in counts.into_iter().enumerate().rev() {
        let rank = index as u8 + 2;
        match count {
            4 => quads = rank,
            3 if trips == 0 => trips = rank,
            2 | 3 => {
                pairs[pair_count] = rank;
                pair_count += 1;
            }
            _ => {}
        }
    }

    let rank = if quads != 0 {
        let kicker = top_ranks::<1>(ranks & !rank_bit(quads))[0];
        HandRank::new(HandCategory::FourOfAKind, [quads, kicker, 0, 0, 0])
    } else if trips != 0 && pair_count != 0 {
        HandRank::new(HandCategory::FullHouse, [trips, pairs[0], 0, 0, 0])
    } else if let Some(flush) = flush {
        HandRank::new(HandCategory::Flush, top_ranks::<5>(flush))
    } else if let Some(high) = mask_straight_high(ranks) {
        HandRank::new(HandCategory::Straight, [high, 0, 0, 0, 0])
    } else if trips != 0 {
        let [first, second] = top_ranks::<2>(ranks & !rank_bit(trips));
        HandRank::new(HandCategory::ThreeOfAKind, [trips, first, second, 0, 0])
    } else if pair_count >= 2 {
        let [first, second, _] = pairs;
        let kicker = top_ranks::<1>(ranks & !rank_bit(first) & !rank_bit(second))[0];
        HandRank::new(HandCategory::TwoPair, [first, second, kicker, 0, 0])
    } else if pair_count == 1 {
        let pair = pairs[0];
        let [first, second, third] = top_ranks::<3>(ranks & !rank_bit(pair));
        HandRank::new(HandCategory::OnePair, [pair, first, second, third, 0])
    } else {
        HandRank::new(HandCategory::HighCard, top_ranks::<5>(ranks))
    };
    Ok(rank)
}

fn rank_bit(rank: u8) -> u16 {
    1 << (rank - 2)
}

/// Highest N distinct face values in descending order.
fn top_ranks<const N: usize>(mut mask: u16) -> [u8; N] {
    std::array::from_fn(|_| {
        debug_assert_ne!(mask, 0, "required kicker exists");
        let index = u16::BITS - 1 - mask.leading_zeros();
        mask ^= 1 << index;
        index as u8 + 2
    })
}

fn mask_straight_high(mask: u16) -> Option<u8> {
    // All possible five-bit windows, longest first.
    let windows = mask & (mask >> 1) & (mask >> 2) & (mask >> 3) & (mask >> 4);
    if windows != 0 {
        let start = u16::BITS - 1 - windows.leading_zeros();
        Some(start as u8 + 6)
    } else {
        (mask & 0x100f == 0x100f).then_some(5)
    }
}

/// Internal ranking of a hand whose physical-card uniqueness is established.
fn rank_distinct_five(cards: [Card; 5]) -> HandRank {
    let mut ranks = [0_u8; 13];
    let mut suits = [0_u8; 4];
    for card in cards {
        ranks[usize::from(card.rank())] += 1;
        suits[usize::from(card.suit())] += 1;
    }

    let flush = suits.contains(&5);
    let straight = straight_high(&ranks);
    if flush && let Some(high) = straight {
        return HandRank::new(HandCategory::StraightFlush, [high, 0, 0, 0, 0]);
    }

    // Visit ranks from ace down to deuce, so all kicker arrays are ordered.
    let mut singles = [0; 5];
    let mut pairs = [0; 2];
    let mut single_count = 0;
    let mut pair_count = 0;
    let mut trips = 0;
    let mut quads = 0;
    for (index, count) in ranks.into_iter().enumerate().rev() {
        let rank = index as u8 + 2;
        match count {
            4 => quads = rank,
            3 => trips = rank,
            2 => {
                pairs[pair_count] = rank;
                pair_count += 1;
            }
            1 => {
                singles[single_count] = rank;
                single_count += 1;
            }
            _ => {}
        }
    }

    if quads != 0 {
        HandRank::new(HandCategory::FourOfAKind, [quads, singles[0], 0, 0, 0])
    } else if trips != 0 && pair_count == 1 {
        HandRank::new(HandCategory::FullHouse, [trips, pairs[0], 0, 0, 0])
    } else if flush {
        HandRank::new(HandCategory::Flush, singles)
    } else if let Some(high) = straight {
        HandRank::new(HandCategory::Straight, [high, 0, 0, 0, 0])
    } else if trips != 0 {
        HandRank::new(
            HandCategory::ThreeOfAKind,
            [trips, singles[0], singles[1], 0, 0],
        )
    } else if pair_count == 2 {
        HandRank::new(
            HandCategory::TwoPair,
            [pairs[0], pairs[1], singles[0], 0, 0],
        )
    } else if pair_count == 1 {
        HandRank::new(
            HandCategory::OnePair,
            [pairs[0], singles[0], singles[1], singles[2], 0],
        )
    } else {
        HandRank::new(HandCategory::HighCard, singles)
    }
}

/// Return the straight's highest face value (five for the ace-low wheel).
fn straight_high(ranks: &[u8; 13]) -> Option<u8> {
    for start in (0..=8).rev() {
        if ranks[start..start + 5].iter().all(|&count| count == 1) {
            return Some(start as u8 + 6);
        }
    }

    (ranks[12] == 1 && ranks[..4] == [1, 1, 1, 1]).then_some(5)
}

#[cfg(test)]
mod tests {
    use crate::{Deck, evaluate::best_seven_direct};

    use super::*;

    #[test]
    fn direct_rank_matches_reference_on_seeded_and_structured_hands() {
        for pass in 0..20_000 {
            let ids = Deck::shuffled(17, pass).ids();
            let hand = std::array::from_fn(|index| Card::try_from(ids[index]).unwrap());
            assert_eq!(best_seven_direct(hand), best_seven(hand));
        }

        // Every possible opposing pair on boards that exercise difficult
        // tie-break rules, including a wheel, multiple sets, three pairs,
        // possible straight flush and a complete royal board.
        for ids in [
            [48, 0, 4, 8, 12],
            [48, 49, 50, 44, 45],
            [0, 1, 4, 5, 8],
            [0, 4, 8, 16, 20],
            [35, 39, 43, 47, 51],
            [4, 5, 6, 8, 9],
        ] {
            let board = ids.map(|id| Card::try_from(id).unwrap());
            for first in 0..52 {
                if ids.contains(&first) {
                    continue;
                }
                for second in first + 1..52 {
                    if ids.contains(&second) {
                        continue;
                    }
                    let mut hand = [board[0]; 7];
                    hand[..5].copy_from_slice(&board);
                    hand[5] = Card::try_from(first).unwrap();
                    hand[6] = Card::try_from(second).unwrap();
                    assert_eq!(
                        best_seven_direct(hand),
                        best_seven(hand),
                        "{ids:?} {first} {second}"
                    );
                }
            }
        }
        let card = Card::try_from(0).unwrap();
        assert_eq!(best_seven_direct([card; 7]), best_seven([card; 7]));
    }
}
