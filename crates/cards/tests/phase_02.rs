use rinnegan_cards::{
    Card, CardError, Deal, Deck, RevealStage, SeatIndex, Stream, StreamDomain, deal,
    validate_unique,
};

fn seat(index: u8) -> SeatIndex {
    SeatIndex::try_from(index).expect("fixture seat is valid")
}

fn ids<const N: usize>(cards: [Card; N]) -> [u8; N] {
    cards.map(Card::id)
}

#[test]
fn card_domain() {
    for id in 0..52 {
        let card = Card::try_from(id).unwrap();
        assert_eq!(card.id(), id);
        assert_eq!(4 * card.rank() + card.suit(), id);
        assert_eq!(card.rank(), id / 4);
        assert_eq!(card.suit(), id % 4);
        let encoded = serde_json::to_string(&card).unwrap();
        assert_eq!(encoded, id.to_string());
        assert_eq!(serde_json::from_str::<Card>(&encoded).unwrap(), card);
    }
    let ace = Card::try_from(51).unwrap();
    assert_eq!((ace.rank(), ace.suit()), (12, 3));
    for id in [52, 255] {
        assert_eq!(Card::try_from(id), Err(CardError::InvalidCard(id)));
        assert!(serde_json::from_str::<Card>(&id.to_string()).is_err());
    }
    assert!(serde_json::from_str::<Card>("-1").is_err());
    assert_eq!(
        validate_unique(&[ace, ace]),
        Err(CardError::DuplicateCard(51))
    );

    let mut deck_ids = std::array::from_fn(|i| i as u8);
    deck_ids[0] = 51;
    assert!(matches!(
        Deck::from_ids(deck_ids),
        Err(CardError::DuplicateCard(51))
    ));
    deck_ids[0] = 52;
    assert!(matches!(
        Deck::from_ids(deck_ids),
        Err(CardError::InvalidCard(52))
    ));
    let holes = [[5, 11], [0, 6], [1, 7], [2, 8], [3, 9], [4, 10]];
    assert!(matches!(
        Deal::from_ids(holes, [12, 13, 14, 15, 11]),
        Err(CardError::DuplicateCard(11))
    ));
    assert!(matches!(
        Deal::from_ids(holes, [12, 13, 14, 15, 52]),
        Err(CardError::InvalidCard(52))
    ));
    assert_eq!(SeatIndex::try_from(6), Err(CardError::InvalidSeat(6)));
}

#[test]
fn ordered_deal() {
    let deck = Deck::from_ids(std::array::from_fn(|i| i as u8)).unwrap();
    let fixture = deck.deal();
    let expected_holes = [[5, 11], [0, 6], [1, 7], [2, 8], [3, 9], [4, 10]];
    let expected_board = [12, 13, 14, 15, 16];
    for (index, expected) in expected_holes.into_iter().enumerate() {
        assert_eq!(ids(fixture.hole_cards(seat(index as u8))), expected);
    }
    assert_eq!(ids(fixture.board()), expected_board);
    for (stage, visible_count) in [
        (RevealStage::Preflop, 0),
        (RevealStage::Flop, 3),
        (RevealStage::Turn, 4),
        (RevealStage::River, 5),
    ] {
        let visible_ids: Vec<_> = fixture
            .visible_board(stage)
            .iter()
            .map(|card| card.id())
            .collect();
        assert_eq!(visible_ids, expected_board[..visible_count]);
    }
    assert_eq!(
        fixture.canonical_bytes(),
        [5, 11, 0, 6, 1, 7, 2, 8, 3, 9, 4, 10, 12, 13, 14, 15, 16]
    );
    let reconstructed = Deal::from_ids(expected_holes, expected_board).unwrap();
    assert_eq!(reconstructed.canonical_bytes(), fixture.canonical_bytes());
    let cards = fixture
        .canonical_bytes()
        .map(|id| Card::try_from(id).unwrap());
    assert_eq!(validate_unique(&cards), Ok(()));
    println!(
        "PHASE02_ORDERED={}",
        serde_json::json!({
            "seat_order": ["BTN", "SB", "BB", "UTG", "HJ", "CO"],
            "holes": expected_holes,
            "board": expected_board,
            "canonical_deal": fixture.canonical_bytes(),
        })
    );
}

fn sample(seed: u64, pass: u64) -> ([u8; 52], [u8; 17]) {
    let deck = Deck::shuffled(seed, pass);
    let deck_ids = deck.ids();
    let deal_ids = deck.deal().canonical_bytes();
    assert_eq!(deal(seed, pass).canonical_bytes(), deal_ids);
    assert_eq!(
        validate_unique(&deck_ids.map(|id| Card::try_from(id).unwrap())),
        Ok(())
    );
    assert_eq!(
        validate_unique(&deal_ids.map(|id| Card::try_from(id).unwrap())),
        Ok(())
    );
    (deck_ids, deal_ids)
}

#[test]
fn stream_isolation() {
    // Golden vectors come from the separate scalar reference_chance.py implementation.
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/chance-v1.json")).unwrap();
    for vector in golden.as_array().unwrap() {
        let seed = vector["master_seed"].as_u64().unwrap();
        let pass = vector["pass_id"].as_u64().unwrap();
        let domain = match vector["domain"].as_str().unwrap() {
            "DEAL" => StreamDomain::Deal,
            "OPPONENT" => StreamDomain::Opponent,
            "PRUNE" => StreamDomain::Prune,
            "ARENA" => StreamDomain::Arena,
            other => panic!("unexpected domain {other}"),
        };
        let mut stream = Stream::new(seed, pass, domain);
        let raw: Vec<_> = (0..8).map(|_| stream.next_u64()).collect();
        assert_eq!(serde_json::json!(raw), vector["raw_words_le"]);
        if domain == StreamDomain::Deal {
            let (deck, deal) = sample(seed, pass);
            assert_eq!(serde_json::json!(deck.as_slice()), vector["deck"]);
            assert_eq!(serde_json::json!(deal), vector["canonical_deal"]);
        }
    }

    let keys = [
        (17, 0),
        (17, 1),
        (17, 999),
        (0, u64::MAX),
        (u64::MAX, 42),
        (u64::MAX, u64::MAX),
    ];
    let sequential: Vec<_> = keys
        .iter()
        .map(|&(seed, pass)| sample(seed, pass))
        .collect();
    for index in (0..keys.len()).rev() {
        let (seed, pass) = keys[index];
        let mut opponent = Stream::new(seed, pass, StreamDomain::Opponent);
        for _ in 0..100 {
            opponent.next_u64();
        }
        assert_eq!(sample(seed, pass), sequential[index]);
    }
    let order = [2, 4, 0, 3, 5, 1];
    let parallel = std::thread::scope(|scope| {
        let handles: Vec<_> = order
            .into_iter()
            .map(|index| {
                let (seed, pass) = keys[index];
                scope.spawn(move || (index, sample(seed, pass)))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    for (index, result) in parallel {
        assert_eq!(result, sequential[index]);
    }

    let receipts: Vec<_> = keys
        .into_iter()
        .zip(sequential)
        .map(|((seed, pass), (deck, deal))| {
            serde_json::json!({"seed": seed, "pass": pass, "deck": deck.as_slice(), "deal": deal})
        })
        .collect();
    println!(
        "PHASE02_STREAMS={}",
        serde_json::to_string(&receipts).unwrap()
    );
}
