use std::time::Instant;

use rinnegan_cards::{Card, CardError, HandCategory, HandRank, best_seven, rank_five};

fn cards<const N: usize>(faces: [(u8, u8); N]) -> [Card; N] {
    faces.map(|(rank, suit)| Card::try_from((rank - 2) * 4 + suit).unwrap())
}

fn five(faces: [(u8, u8); 5]) -> HandRank {
    rank_five(cards(faces)).unwrap()
}

fn assert_rank(rank: HandRank, category: HandCategory, tie_break: [u8; 5], label: &str) {
    assert_eq!(rank.category(), category, "{label}");
    assert_eq!(rank.tie_break(), tie_break, "{label}");
}

#[test]
fn wheel() {
    let ace_low = five([(14, 0), (2, 1), (3, 2), (4, 3), (5, 0)]);
    let six_high = five([(2, 0), (3, 1), (4, 2), (5, 3), (6, 0)]);
    let wrapping = five([(12, 0), (13, 1), (14, 2), (2, 3), (3, 0)]);

    assert_rank(ace_low, HandCategory::Straight, [5, 0, 0, 0, 0], "wheel");
    assert_rank(
        six_high,
        HandCategory::Straight,
        [6, 0, 0, 0, 0],
        "six-high",
    );
    assert_rank(
        wrapping,
        HandCategory::HighCard,
        [14, 13, 12, 3, 2],
        "QKA23 cannot wrap",
    );
    assert!(six_high > ace_low);

    let wheel_flush = five([(14, 2), (2, 2), (3, 2), (4, 2), (5, 2)]);
    let six_flush = five([(2, 1), (3, 1), (4, 1), (5, 1), (6, 1)]);
    assert_rank(
        wheel_flush,
        HandCategory::StraightFlush,
        [5, 0, 0, 0, 0],
        "wheel straight flush",
    );
    assert!(six_flush > wheel_flush);

    // Independent literal fixtures cover the category and every kicker slot.
    let fixtures = [
        (
            [(14, 0), (12, 2), (10, 1), (7, 3), (3, 0)],
            HandCategory::HighCard,
            [14, 12, 10, 7, 3],
        ),
        (
            [(8, 0), (8, 1), (14, 2), (10, 3), (3, 0)],
            HandCategory::OnePair,
            [8, 14, 10, 3, 0],
        ),
        (
            [(11, 0), (11, 1), (5, 2), (5, 3), (14, 0)],
            HandCategory::TwoPair,
            [11, 5, 14, 0, 0],
        ),
        (
            [(9, 0), (9, 1), (9, 2), (14, 3), (12, 0)],
            HandCategory::ThreeOfAKind,
            [9, 14, 12, 0, 0],
        ),
        (
            [(6, 0), (7, 1), (8, 2), (9, 3), (10, 0)],
            HandCategory::Straight,
            [10, 0, 0, 0, 0],
        ),
        (
            [(14, 2), (11, 2), (9, 2), (6, 2), (2, 2)],
            HandCategory::Flush,
            [14, 11, 9, 6, 2],
        ),
        (
            [(7, 0), (7, 1), (7, 2), (13, 0), (13, 1)],
            HandCategory::FullHouse,
            [7, 13, 0, 0, 0],
        ),
        (
            [(4, 0), (4, 1), (4, 2), (4, 3), (12, 0)],
            HandCategory::FourOfAKind,
            [4, 12, 0, 0, 0],
        ),
        (
            [(9, 3), (10, 3), (11, 3), (12, 3), (13, 3)],
            HandCategory::StraightFlush,
            [13, 0, 0, 0, 0],
        ),
    ];
    let mut previous = None;
    for (faces, category, tie_break) in fixtures {
        let rank = five(faces);
        assert_rank(rank, category, tie_break, "literal category fixture");
        if let Some(previous) = previous {
            assert!(rank > previous, "category ordering: {category:?}");
        }
        let rotated_suits = faces.map(|(rank, suit)| (rank, (suit + 1) % 4));
        assert_eq!(rank, five(rotated_suits), "suits cannot break a tie");
        let mut permuted = faces;
        permuted.rotate_left(2);
        assert_eq!(rank, five(permuted));
        previous = Some(rank);
    }

    assert!(
        five([(8, 0), (8, 1), (14, 2), (10, 3), (4, 0)])
            > five([(8, 0), (8, 1), (14, 2), (10, 3), (3, 0)]),
        "third kicker breaks a pair tie",
    );
    assert!(
        five([(11, 0), (11, 1), (6, 2), (6, 3), (2, 0)])
            > five([(11, 0), (11, 1), (5, 2), (5, 3), (14, 0)]),
        "second pair takes precedence over the kicker",
    );
    assert!(
        five([(14, 2), (11, 2), (9, 2), (6, 2), (3, 2)])
            > five([(14, 2), (11, 2), (9, 2), (6, 2), (2, 2)]),
        "fifth card breaks a flush tie",
    );
    println!("wheel, six-high, wrap rejection, category and kicker fixtures passed");
}

#[test]
fn double_trips() {
    let mut seven = cards([(14, 0), (14, 1), (14, 2), (13, 0), (13, 1), (13, 2), (2, 3)]);
    let rank = best_seven(seven).unwrap();
    assert_rank(
        rank,
        HandCategory::FullHouse,
        [14, 13, 0, 0, 0],
        "aces full of kings",
    );
    seven.reverse();
    assert_eq!(best_seven(seven).unwrap(), rank);

    // The highest possible board hand is tied for every legal private pair.
    let board = cards([(10, 3), (11, 3), (12, 3), (13, 3), (14, 3)]);
    let board_rank = rank_five(board).unwrap();
    assert_rank(
        board_rank,
        HandCategory::StraightFlush,
        [14, 0, 0, 0, 0],
        "board royal flush",
    );

    let mut legal_pairs = 0;
    for first in 0..52 {
        let first = Card::try_from(first).unwrap();
        if board.contains(&first) {
            continue;
        }
        for second in first.id() + 1..52 {
            let second = Card::try_from(second).unwrap();
            if board.contains(&second) {
                continue;
            }

            let hand = [
                first, second, board[0], board[1], board[2], board[3], board[4],
            ];
            assert_eq!(best_seven(hand).unwrap(), board_rank);
            legal_pairs += 1;
        }
    }
    assert_eq!(legal_pairs, 1081);

    // Validate the entire physical hand before enumerating its subsets.
    let mut duplicate = seven;
    duplicate[6] = duplicate[0];
    assert!(matches!(
        best_seven(duplicate),
        Err(CardError::DuplicateCard(_))
    ));
    let mut duplicate_five = board;
    duplicate_five[4] = duplicate_five[0];
    assert!(matches!(
        rank_five(duplicate_five),
        Err(CardError::DuplicateCard(_))
    ));
    println!("double trips, all {legal_pairs} board royal-flush ties, duplicate rejection passed");
}

#[test]
fn category_counts() {
    const EXPECTED: [u64; 9] = [
        1_302_540, 1_098_240, 123_552, 54_912, 10_200, 5_108, 3_744, 624, 40,
    ];
    const CATEGORIES: [HandCategory; 9] = [
        HandCategory::HighCard,
        HandCategory::OnePair,
        HandCategory::TwoPair,
        HandCategory::ThreeOfAKind,
        HandCategory::Straight,
        HandCategory::Flush,
        HandCategory::FullHouse,
        HandCategory::FourOfAKind,
        HandCategory::StraightFlush,
    ];

    let started = Instant::now();
    let deck: [Card; 52] = std::array::from_fn(|id| Card::try_from(id as u8).unwrap());
    let mut counts = [0_u64; 9];

    // Increasing IDs enumerate every combination exactly once.
    for a in 0..48 {
        for b in a + 1..49 {
            for c in b + 1..50 {
                for d in c + 1..51 {
                    for e in d + 1..52 {
                        let hand = [deck[a], deck[b], deck[c], deck[d], deck[e]];
                        let rank = rank_five(hand).unwrap();
                        let index = rank.category() as usize;
                        counts[index] += 1;
                        assert!(
                            counts[index] <= EXPECTED[index],
                            "category {:?} exceeded the reference count at IDs {:?}",
                            rank.category(),
                            hand.map(Card::id)
                        );
                        let permutation = [hand[2], hand[4], hand[1], hand[0], hand[3]];
                        assert_eq!(
                            rank_five(permutation).unwrap(),
                            rank,
                            "permutation mismatch at IDs {:?}",
                            hand.map(Card::id)
                        );
                    }
                }
            }
        }
    }

    assert_eq!(counts.iter().sum::<u64>(), 2_598_960);
    for ((category, count), expected) in CATEGORIES.into_iter().zip(counts).zip(EXPECTED) {
        assert_eq!(count, expected, "category {category:?}");
        println!("category {category:?}: {count}");
    }
    let census = serde_json::json!({
        "high_card": counts[0],
        "one_pair": counts[1],
        "two_pair": counts[2],
        "three_of_a_kind": counts[3],
        "straight": counts[4],
        "flush": counts[5],
        "full_house": counts[6],
        "four_of_a_kind": counts[7],
        "straight_flush": counts[8],
        "total": counts.iter().sum::<u64>(),
    });
    println!("PHASE03_CENSUS={census}");
    println!(
        "census and permutation checks: 2598960 distinct hands in {:.3}s",
        started.elapsed().as_secs_f64()
    );
}
