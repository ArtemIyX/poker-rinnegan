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
