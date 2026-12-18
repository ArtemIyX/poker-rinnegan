use rinnegan_cards::{
    Card, Deal, HandCategory, HandRank, RevealStage, SeatIndex, Stream, StreamDomain, best_seven,
    deal,
};
use rinnegan_game::{PublicState, RawRules, Seat, observe_actor, observe_cards};
use serde_json::json;

// Independent reference chance vector for the frozen micro seed/pass.
const EXPECTED_DEAL: [u8; 17] = [
    18, 51, 3, 11, 12, 21, 39, 23, 29, 17, 31, 33, 26, 42, 34, 19, 50,
];

// Literal ranks derived from the known cards below, in named seat order.
// Board 8h Qh Th 6s Ah: BTN 6h As, SB 2s 4s, BB 5c 7d,
// UTG Js 7s, HJ 9d 6d, CO 9s Td.
const EXPECTED_RANKS: [(HandCategory, [u8; 5]); 6] = [
    (HandCategory::Flush, [14, 12, 10, 8, 6]),
    (HandCategory::HighCard, [14, 12, 10, 8, 6]),
    (HandCategory::HighCard, [14, 12, 10, 8, 7]),
    (HandCategory::HighCard, [14, 12, 11, 10, 8]),
    (HandCategory::OnePair, [6, 14, 12, 10, 0]),
    (HandCategory::OnePair, [10, 14, 12, 9, 0]),
];

const STAGES: [(RevealStage, usize); 4] = [
    (RevealStage::Preflop, 0),
    (RevealStage::Flop, 3),
    (RevealStage::Turn, 4),
    (RevealStage::River, 5),
];

fn ranks(deal: &Deal) -> [HandRank; 6] {
    Seat::ORDER.map(|seat| {
        let index = SeatIndex::try_from(seat.index() as u8).unwrap();
        let [first, second] = deal.hole_cards(index);
        let [flop1, flop2, flop3, turn, river] = deal.board();
        best_seven([first, second, flop1, flop2, flop3, turn, river]).unwrap()
    })
}

#[test]
fn seeded_showdown() {
    let rules: RawRules =
        toml::from_str(include_str!("../../../configs/rules/sixmax-v1.toml")).unwrap();
    let rules = rules.validate().unwrap();
    let profile: toml::Value = toml::from_str(include_str!("../../../configs/micro.toml")).unwrap();
    let seed = u64::try_from(profile["seed"].as_integer().unwrap()).unwrap();
    assert_eq!(seed, 17);
    let pass = 0;
    let initial = deal(seed, pass);
    assert_eq!(initial.canonical_bytes(), EXPECTED_DEAL);

    let state = PublicState::new(&rules).unwrap();
    let preflop = observe_actor(&state, &initial, Seat::Utg).unwrap();
    assert_eq!(preflop.public(), state.snapshot());
    assert_eq!(preflop.cards().hole_cards().map(Card::id), [39, 23]);
    assert!(preflop.cards().board().is_empty());

    let observations = Seat::ORDER.map(|seat| {
        STAGES.map(|(stage, visible)| {
            let observation = observe_cards(&initial, seat, stage).unwrap();
            let start = 2 * seat.index();
            let hole_ids = observation.hole_cards().map(Card::id);
            let visible_ids = observation
                .board()
                .iter()
                .map(|card| card.id())
                .collect::<Vec<_>>();
            assert_eq!(hole_ids, EXPECTED_DEAL[start..start + 2]);
            assert_eq!(visible_ids, EXPECTED_DEAL[12..12 + visible]);
            let serialized = serde_json::to_value(observation).unwrap();
            assert_eq!(
                serialized,
                json!({"seat": seat, "hole_cards": hole_ids, "board": visible_ids})
            );
            serialized
        })
    });

    let rank_vector = ranks(&initial);
    assert_eq!(
        rank_vector.map(|rank| (rank.category(), rank.tie_break())),
        EXPECTED_RANKS
    );

    let mut opponent = Stream::new(seed, pass, StreamDomain::Opponent);
    for _ in 0..100 {
        opponent.next_u64();
    }
    let replayed = deal(seed, pass);
    assert_eq!(replayed.canonical_bytes(), EXPECTED_DEAL);
    assert_eq!(ranks(&replayed), rank_vector);

    let passes = [0, 1, 17, u64::MAX];
    let direct = passes.map(|id| (deal(seed, id).canonical_bytes(), ranks(&deal(seed, id))));
    for (index, id) in passes.into_iter().enumerate().rev() {
        let replayed = deal(seed, id);
        assert_eq!(
            (replayed.canonical_bytes(), ranks(&replayed)),
            direct[index]
        );
    }

    // Only the trusted test fixture emits the complete physical card array.
    // Policy-facing observations above are individually limited to visible cards.
    println!(
        "SEEDED_SHOWDOWN={}",
        json!({
            "seed": seed,
            "pass": pass,
            "rules_fingerprint": rules.fingerprint().to_string(),
            "private_fixture_deal": EXPECTED_DEAL,
            "observations": observations,
            "seat_ranks": rank_vector,
        })
    );
}
