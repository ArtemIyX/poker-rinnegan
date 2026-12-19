//! Phase 09 acceptance for preflop classes, grouped suit orbits and visibility.

use rinnegan_abstraction::{
    CARD_ENCODING_VERSION, CardIdentityError, CardInput, PreflopClass, preflop_class,
};
use rinnegan_cards::{Card, CardError, Deal};
use rinnegan_game::{
    Action, ActionError, Chips, HandContext, ObservationError, PublicState, RawRules, Seat, Street,
    ValidatedRules, apply, observe_actor, reveal_next,
};
use serde_json::json;

const STREETS: [Street; 4] = [Street::Preflop, Street::Flop, Street::Turn, Street::River];

fn card(id: u8) -> Card {
    Card::try_from(id).unwrap()
}

#[test]
fn class_census() {
    let mut counts = [0_u16; PreflopClass::COUNT];
    let mut total = 0;
    for first in 0..52 {
        for second in first + 1..52 {
            let hole = [card(first), card(second)];
            let id = preflop_class(hole).unwrap();
            assert_eq!(id, preflop_class([hole[1], hole[0]]).unwrap());
            counts[usize::from(id.id())] += 1;
            total += 1;
        }
    }

    assert_eq!(total, 1_326);
    let mut rows = Vec::with_capacity(PreflopClass::COUNT);
    for (id, count) in counts.into_iter().enumerate() {
        let row = id / 13;
        let column = id % 13;
        let expected = match row.cmp(&column) {
            std::cmp::Ordering::Equal => 6,
            std::cmp::Ordering::Greater => 4,
            std::cmp::Ordering::Less => 12,
        };
        assert_eq!(count, expected, "class {id} ({row}, {column})");
        rows.push(json!({"id": id, "row": row, "column": column, "count": count}));
    }
    assert_eq!(counts.iter().filter(|&&count| count == 6).count(), 13);
    assert_eq!(counts.iter().filter(|&&count| count == 4).count(), 78);
    assert_eq!(counts.iter().filter(|&&count| count == 12).count(), 78);
    for (ids, class) in [
        ([0, 1], 0),
        ([48, 44], 167),
        ([48, 45], 155),
        ([48, 49], 168),
    ] {
        assert_eq!(preflop_class(ids.map(card)).unwrap().id(), class);
    }
    assert_eq!(
        preflop_class([card(0), card(0)]),
        Err(CardIdentityError::Card(CardError::DuplicateCard(0))),
    );

    println!(
        "PHASE09_CLASS_CENSUS={}",
        json!({"physical_pairs": total, "classes": 169, "multiplicities": [[6,13],[4,78],[12,78]], "rows": rows})
    );
}

// Independent recursive permutation enumeration, without using the
// production permutation table or fixed-layout candidate builder.
fn permutations() -> Vec<[u8; 4]> {
    fn recurse(current: &mut [u8; 4], position: usize, output: &mut Vec<[u8; 4]>) {
        if position == current.len() {
            output.push(*current);
        } else {
            for other in position..current.len() {
                current.swap(position, other);
                recurse(current, position + 1, output);
                current.swap(position, other);
            }
        }
    }
    let mut result = Vec::with_capacity(24);
    recurse(&mut [0, 1, 2, 3], 0, &mut result);
    result
}

fn permute(card: Card, permutation: &[u8; 4]) -> Card {
    Card::try_from(4 * card.rank() + permutation[usize::from(card.suit())]).unwrap()
}

fn reference(hole: [Card; 2], board: &[Card], permutations: &[[u8; 4]]) -> Vec<u8> {
    let flop = board.get(..3).unwrap_or_default();
    let turn = board.get(3..4).unwrap_or_default();
    let river = board.get(4..5).unwrap_or_default();
    permutations
        .iter()
        .map(|permutation| {
            let mut encoding = vec![1];
            for group in [&hole[..], flop, turn, river] {
                let mut ids: Vec<_> = group
                    .iter()
                    .map(|&card| permute(card, permutation).id())
                    .collect();
                ids.sort();
                encoding.push(u8::try_from(ids.len()).unwrap());
                encoding.extend(ids);
            }
            encoding
        })
        .min()
        .unwrap()
}

struct OrbitFixture {
    hole: [u8; 2],
    board: [u8; 5],
    vectors: [&'static [u8]; 4],
}

const CORPUS: [OrbitFixture; 2] = [
    OrbitFixture {
        hole: [47, 49],
        board: [0, 1, 6, 18, 35],
        vectors: [
            &[1, 2, 44, 49, 0, 0, 0],
            &[1, 2, 44, 49, 3, 1, 2, 7, 0, 0],
            &[1, 2, 44, 49, 3, 1, 2, 7, 1, 19, 0],
            &[1, 2, 44, 49, 3, 1, 2, 7, 1, 19, 1, 32],
        ],
    },
    OrbitFixture {
        hole: [48, 50],
        board: [17, 20, 21, 34, 11],
        vectors: [
            &[1, 2, 48, 49, 0, 0, 0],
            &[1, 2, 48, 49, 3, 18, 20, 22, 0, 0],
            &[1, 2, 48, 49, 3, 18, 20, 22, 1, 33, 0],
            &[1, 2, 48, 49, 3, 18, 20, 22, 1, 33, 1, 11],
        ],
    },
];

const FLOP_ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

#[test]
fn suit_orbit() {
    assert_eq!(CARD_ENCODING_VERSION, 1);
    let permutations = permutations();
    let mut unique = permutations.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), 24);

    // Check negative controls before any corpus vector comparison so the
    // deliberate turn/river sorting mutant fails this specific assertion.
    let hole = CORPUS[0].hole.map(card);
    let board = CORPUS[0].board.map(card);
    let original = CardInput::new(Street::River, hole, &board)
        .unwrap()
        .canonical();
    let mut swapped = board;
    swapped.swap(3, 4);
    let reversed = CardInput::new(Street::River, hole, &swapped)
        .unwrap()
        .canonical();
    assert_ne!(
        original, reversed,
        "turn/river reveal order must remain distinct"
    );
    let changed = CardInput::new(Street::River, [card(43), hole[1]], &board)
        .unwrap()
        .canonical();
    assert_ne!(
        original, changed,
        "visible rank change must remain distinct"
    );

    let mut corpus = Vec::new();
    let mut orbit_cases = 0;
    for fixture in CORPUS {
        let hole = fixture.hole.map(card);
        let board = fixture.board.map(card);
        for (street, expected) in STREETS.into_iter().zip(fixture.vectors) {
            let count = street.visible_count();
            let input = CardInput::new(street, hole, &board[..count]).unwrap();
            assert_eq!(input.canonical().as_bytes(), expected);
            assert_eq!(reference(hole, &board[..count], &permutations), expected);

            for permutation in &permutations {
                let renamed_hole = hole.map(|card| permute(card, permutation));
                let renamed_board = board.map(|card| permute(card, permutation));
                for pair in [renamed_hole, [renamed_hole[1], renamed_hole[0]]] {
                    for order in FLOP_ORDERS {
                        let mut reordered = renamed_board;
                        for (slot, index) in reordered[..3].iter_mut().zip(order) {
                            *slot = renamed_board[index];
                        }
                        let candidate = CardInput::new(street, pair, &reordered[..count]).unwrap();
                        assert_eq!(candidate.canonical().as_bytes(), expected);
                        orbit_cases += 1;
                    }
                }
            }
            corpus.push(json!({
                "street": street,
                "hole": fixture.hole,
                "board": &fixture.board[..count],
                "canonical": expected
            }));
        }
    }

    // Reject malformed lengths and physical duplicates anywhere in the input.
    for street in STREETS {
        for count in 0..=board.len() {
            if count != street.visible_count() {
                assert_eq!(
                    CardInput::new(street, hole, &board[..count]),
                    Err(CardIdentityError::BoardLength {
                        street,
                        expected: street.visible_count(),
                        actual: count,
                    })
                );
            }
        }
    }
    assert_eq!(
        CardInput::new(Street::River, hole, &[card(0); 6]),
        Err(CardIdentityError::BoardLength {
            street: Street::River,
            expected: 5,
            actual: 6
        })
    );
    assert_eq!(
        CardInput::new(Street::Preflop, [hole[0]; 2], &[]),
        Err(CardIdentityError::Card(CardError::DuplicateCard(
            hole[0].id()
        )))
    );
    let mut repeated = board;
    repeated[2] = hole[0];
    assert_eq!(
        CardInput::new(Street::Flop, hole, &repeated[..3]),
        Err(CardIdentityError::Card(CardError::DuplicateCard(
            hole[0].id()
        )))
    );
    repeated = board;
    repeated[4] = repeated[3];
    assert_eq!(
        CardInput::new(Street::River, hole, &repeated),
        Err(CardIdentityError::Card(CardError::DuplicateCard(
            board[3].id()
        )))
    );

    println!(
        "PHASE09_SUIT_ORBIT={}",
        json!({
            "version": CARD_ENCODING_VERSION,
            "permutations": permutations.len(),
            "orbit_cases": orbit_cases,
            "corpus": corpus,
            "negative_controls": {
                "original": original.as_bytes(),
                "turn_river_reversed": reversed.as_bytes(),
                "changed_visible_rank": changed.as_bytes()
            },
            "reference_matches": true
        })
    );
}

fn rules() -> ValidatedRules {
    RawRules {
        schema: 1,
        id: "sixmax-v1".into(),
        seats: Seat::ORDER,
        stack_chips: 10_000,
        small_blind: 50,
        big_blind: 100,
        ante: 0,
        rake: 0,
    }
    .validate()
    .unwrap()
}

fn reach_bb_preflop(context: &HandContext, raise: bool) -> PublicState {
    let mut state = PublicState::with_context(&rules(), context).unwrap();
    let opening = if raise {
        Action::RaiseTo(Chips::new(250))
    } else {
        Action::Call
    };
    state = apply(&state, Seat::Utg, opening).unwrap();
    for seat in [Seat::Hj, Seat::Co, Seat::Btn, Seat::Sb] {
        state = apply(&state, seat, Action::Fold).unwrap();
    }
    assert_eq!(state.snapshot().phase.actor(), Some(Seat::Bb));
    state
}

fn input_from(state: &PublicState, context: &HandContext) -> CardInput {
    let actor = state.snapshot().phase.actor().unwrap();
    let observation = observe_actor(state, context.deal(), actor).unwrap();
    CardInput::try_from(&observation).unwrap()
}

#[test]
fn hidden_swap() {
    // All full deals and hidden identities belong only to this fixture.
    // The receipt below contains only projected keys and public comparisons.
    let holes = [[5, 11], [0, 6], [1, 7], [47, 49], [3, 9], [4, 10]];
    let board = [12, 13, 14, 18, 35];
    let original = HandContext::new(
        "hidden-swap-original",
        Deal::from_ids(holes, board).unwrap(),
    )
    .unwrap();
    let mut changed_holes = holes;
    let mut changed_board = board;
    std::mem::swap(
        &mut changed_holes[Seat::Hj.index()][0],
        &mut changed_board[4],
    );
    let changed = HandContext::new(
        "hidden-swap-changed",
        Deal::from_ids(changed_holes, changed_board).unwrap(),
    )
    .unwrap();

    let original_pre = reach_bb_preflop(&original, true);
    let changed_pre = reach_bb_preflop(&changed, true);
    let original_input = input_from(&original_pre, &original);
    let changed_input = input_from(&changed_pre, &changed);
    assert_eq!(original_pre.snapshot(), changed_pre.snapshot());
    assert_eq!(
        original_input.preflop_class(),
        changed_input.preflop_class()
    );
    assert_eq!(original_input.canonical(), changed_input.canonical());

    let original_flop = reveal_next(
        &apply(&original_pre, Seat::Bb, Action::Call).unwrap(),
        &original,
    )
    .unwrap();
    let changed_flop = reveal_next(
        &apply(&changed_pre, Seat::Bb, Action::Call).unwrap(),
        &changed,
    )
    .unwrap();
    assert_eq!(original_flop.snapshot().phase.actor(), Some(Seat::Bb));
    assert_eq!(original_flop.snapshot(), changed_flop.snapshot());
    let original_flop_input = input_from(&original_flop, &original);
    let changed_flop_input = input_from(&changed_flop, &changed);
    assert_eq!(
        original_flop_input.preflop_class(),
        original_input.preflop_class()
    );
    assert_eq!(
        original_flop_input.preflop_class(),
        changed_flop_input.preflop_class()
    );
    assert_eq!(
        original_flop_input.canonical(),
        changed_flop_input.canonical()
    );

    for state in [&original_pre, &original_flop] {
        assert_eq!(
            observe_actor(state, changed.deal(), Seat::Bb),
            Err(ObservationError::State(ActionError::ContextMismatch))
        );
        assert_eq!(
            observe_actor(state, original.deal(), Seat::Utg),
            Err(ObservationError::WrongActor {
                expected: Seat::Bb,
                actual: Seat::Utg
            })
        );
    }

    let alternate_pre = reach_bb_preflop(&original, false);
    let alternate_flop = reveal_next(
        &apply(&alternate_pre, Seat::Bb, Action::Check).unwrap(),
        &original,
    )
    .unwrap();
    let alternate_input = input_from(&alternate_flop, &original);
    assert_ne!(
        original_flop.snapshot().history,
        alternate_flop.snapshot().history
    );
    assert_ne!(original_flop.snapshot().pot, alternate_flop.snapshot().pot);
    assert_eq!(original_flop_input.canonical(), alternate_input.canonical());

    println!(
        "PHASE09_HIDDEN_SWAP={}",
        json!({
            "preflop_class": original_input.preflop_class().id(),
            "preflop_original": original_input.canonical().as_bytes(),
            "preflop_hidden_swap": changed_input.canonical().as_bytes(),
            "flop_original": original_flop_input.canonical().as_bytes(),
            "flop_hidden_swap": changed_flop_input.canonical().as_bytes(),
            "flop_alternate_history": alternate_input.canonical().as_bytes(),
            "original_pot": original_flop.snapshot().pot.get(),
            "alternate_pot": alternate_flop.snapshot().pot.get(),
            "public_history_matches_hidden_swap": true,
            "public_history_distinguishes_alternate": true,
            "wrong_deal_rejected": true,
            "wrong_actor_rejected": true
        })
    );
}
