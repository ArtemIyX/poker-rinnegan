use Action::{Bet, Call, Check, Fold, Raise};
use Rank::{Jack, King, Queen};
use rinnegan_cfr::{
    Action, Deal, Game, InfoKey, InfoRow, Node, NodeId, Profile, Rank, kuhn, leduc, three_seat,
};
use std::collections::{BTreeMap, BTreeSet};

fn follow(game: &Game, deal: &Deal, actions: &[Action]) -> NodeId {
    let mut node = deal.root;
    for action in actions {
        let Node::Decision { row, children } = game.node(node) else {
            panic!("terminal encountered before end of requested history");
        };
        let index = game.rows()[*row]
            .actions
            .iter()
            .position(|candidate| candidate == action)
            .expect("legal fixture action");
        node = children[index];
    }
    node
}

fn payout(game: &Game, deal: &Deal, actions: &[Action]) -> [f64; 3] {
    match game.node(follow(game, deal, actions)) {
        Node::Terminal(utilities) => *utilities,
        Node::Decision { .. } => panic!("history did not reach terminal"),
    }
}

fn choose_deal<'game>(game: &'game Game, private: &[Rank], public: Option<Rank>) -> &'game Deal {
    game.deals()
        .iter()
        .find(|deal| &deal.private[..game.seats()] == private && deal.public == public)
        .expect("known fixture deal")
}

fn observe(game: &Game, deal: &Deal, actions: &[Action]) -> InfoKey {
    let Node::Decision { row, .. } = game.node(follow(game, deal, actions)) else {
        panic!("terminal has no observation");
    };
    game.rows()[*row].key.clone()
}

fn check_every_terminal(game: &Game) {
    for id in 0..game.node_count() {
        if let Node::Terminal(utilities) = game.node(id) {
            assert_eq!(utilities.iter().sum::<f64>(), 0.0);
            assert!(utilities.iter().all(|utility| utility.is_finite()));
        }
    }
}

#[test]
fn kuhn_visibility_and_called_fold_payoffs() {
    let game = kuhn::game().unwrap();
    let first = choose_deal(&game, &[Jack, Queen], None);
    let hidden_swap = choose_deal(&game, &[Jack, King], None);
    assert_eq!(observe(&game, first, &[]), observe(&game, hidden_swap, &[]));
    assert_ne!(
        observe(&game, first, &[Bet]),
        observe(&game, hidden_swap, &[Bet])
    );
    assert_eq!(payout(&game, first, &[Bet, Fold]), [1.0, -1.0, 0.0]);
    assert_eq!(payout(&game, first, &[Check, Bet, Fold]), [-1.0, 1.0, 0.0]);
    assert_eq!(payout(&game, first, &[Bet, Call]), [-2.0, 2.0, 0.0]);
    assert_eq!(payout(&game, first, &[Check, Bet, Call]), [-2.0, 2.0, 0.0]);
    assert_eq!(game.rows().len(), 12);
    assert_eq!(
        game.rows()
            .iter()
            .map(|row| row.actions.len())
            .sum::<usize>(),
        24
    );
    check_every_terminal(&game);
}

#[test]
fn leduc_physical_deal_multiplicities_and_visibility() {
    let game = leduc::game().unwrap();
    assert_eq!(game.deals().len(), 120);
    let mut copies: BTreeMap<[u8; 2], BTreeSet<u8>> = BTreeMap::new();
    let mut rank_deals = BTreeMap::new();
    for deal in game.deals() {
        let [first, second, board] = deal.physical;
        assert_ne!(first, second);
        assert_ne!(first, board);
        assert_ne!(second, board);
        assert_eq!(deal.probability, 1.0 / 120.0);
        copies.entry([first, second]).or_default().insert(board);
        *rank_deals
            .entry((deal.private[0], deal.private[1], deal.public))
            .or_insert(0) += 1;
    }
    assert_eq!(copies.len(), 30);
    assert!(copies.values().all(|boards| boards.len() == 4));
    assert_eq!(rank_deals[&(Jack, Jack, Some(Queen))], 4);
    assert_eq!(rank_deals[&(Jack, Queen, Some(King))], 8);
    assert!(!rank_deals.contains_key(&(Jack, Jack, Some(Jack))));

    let a = choose_deal(&game, &[Jack, Queen], Some(Queen));
    let b = choose_deal(&game, &[Jack, King], Some(King));
    let same_visible_rank = choose_deal(&game, &[Jack, King], Some(Queen));
    assert_eq!(observe(&game, a, &[]), observe(&game, b, &[]));
    assert_eq!(
        observe(&game, a, &[Check, Check]),
        observe(&game, same_visible_rank, &[Check, Check])
    );
    assert_ne!(
        observe(&game, a, &[Check, Check]),
        observe(&game, b, &[Check, Check])
    );
    assert_eq!(observe(&game, a, &[]).public_rank, None);
    assert_eq!(observe(&game, a, &[Check, Check]).public_rank, Some(Queen));

    // Physical copies differ but the same rank observation produces one key.
    let other_copy = game
        .deals()
        .iter()
        .find(|deal| {
            deal.private == a.private && deal.public == a.public && deal.physical != a.physical
        })
        .unwrap();
    assert_eq!(observe(&game, a, &[]), observe(&game, other_copy, &[]));
    assert_eq!(
        observe(&game, a, &[Check, Check]),
        observe(&game, other_copy, &[Check, Check])
    );
    check_every_terminal(&game);
}

#[test]
fn leduc_payouts_round_caps_and_ties() {
    let game = leduc::game().unwrap();
    let pair = choose_deal(&game, &[Jack, King], Some(Jack));
    let high = choose_deal(&game, &[King, Jack], Some(Queen));
    let tie = choose_deal(&game, &[Jack, Jack], Some(King));
    let all_checks = [Check, Check, Check, Check];
    assert_eq!(payout(&game, pair, &all_checks), [1.0, -1.0, 0.0]);
    assert_eq!(payout(&game, high, &all_checks), [1.0, -1.0, 0.0]);
    assert_eq!(payout(&game, tie, &all_checks), [0.0; 3]);
    assert_eq!(payout(&game, tie, &[Bet, Call, Bet, Call]), [0.0; 3]);
    assert_eq!(payout(&game, pair, &[Bet, Fold]), [1.0, -1.0, 0.0]);
    assert_eq!(
        payout(&game, pair, &[Bet, Call, Bet, Fold]),
        [3.0, -3.0, 0.0]
    );

    let cap = [Bet, Raise, Raise];
    let Node::Decision { row, .. } = game.node(follow(&game, pair, &cap)) else {
        panic!("raise cap still permits fold or call");
    };
    assert_eq!(game.rows()[*row].actions, [Fold, Call]);
    assert_eq!(
        payout(&game, pair, &[Bet, Raise, Raise, Fold]),
        [5.0, -5.0, 0.0]
    );
    let second_cap = [Bet, Raise, Raise, Call, Bet, Raise, Raise];
    let Node::Decision { row, .. } = game.node(follow(&game, pair, &second_cap)) else {
        panic!("raise cap still permits fold or call");
    };
    assert_eq!(game.rows()[*row].actions, [Fold, Call]);
    assert_eq!(
        payout(
            &game,
            pair,
            &[Bet, Raise, Raise, Call, Bet, Raise, Raise, Call]
        ),
        [19.0, -19.0, 0.0]
    );
}

#[test]
fn three_seat_all_payout_shapes_and_clockwise_responses() {
    let game = three_seat::game().unwrap();
    assert_eq!(game.deals().len(), 6);
    let deal = choose_deal(&game, &[Jack, Queen, King], None);
    assert_eq!(
        payout(&game, deal, &[Check, Check, Check]),
        [-1.0, -1.0, 2.0]
    );
    assert_eq!(payout(&game, deal, &[Bet, Fold, Fold]), [2.0, -1.0, -1.0]);
    assert_eq!(payout(&game, deal, &[Bet, Fold, Call]), [-2.0, -1.0, 3.0]);
    assert_eq!(payout(&game, deal, &[Bet, Call, Call]), [-2.0, -2.0, 4.0]);
    // The earlier checker still responds when player one opens.
    assert_eq!(observe(&game, deal, &[Check, Bet, Call]).actor, 0);
    assert_eq!(
        payout(&game, deal, &[Check, Bet, Call, Fold]),
        [-1.0, -2.0, 3.0]
    );
    let hidden_swap = choose_deal(&game, &[Jack, King, Queen], None);
    assert_eq!(observe(&game, deal, &[]), observe(&game, hidden_swap, &[]));
    check_every_terminal(&game);
}

fn simple_game(private_rank: Rank) -> Game {
    Game::new(
        2,
        vec![InfoRow {
            key: InfoKey {
                actor: 0,
                private_rank,
                public_rank: None,
                history: vec![],
            },
            actions: vec![Check, Bet],
        }],
        vec![
            Node::Terminal([1.0, -1.0, 0.0]),
            Node::Decision {
                row: 0,
                children: vec![0, 0],
            },
        ],
        vec![Deal {
            root: 1,
            probability: 1.0,
            private: [private_rank, Queen, Jack],
            public: None,
            physical: [0, 1, u8::MAX],
        }],
    )
    .unwrap()
}

#[test]
fn profile_domain_and_probability_validation() {
    let game = simple_game(Jack);
    let profile = Profile::uniform(&game);
    profile.validate(&simple_game(Jack)).unwrap();
    assert!(profile.validate(&simple_game(King)).is_err());
    for row in [
        vec![0.4, 0.4],
        vec![f64::NAN, 1.0],
        vec![f64::INFINITY, 0.0],
        vec![-0.1, 1.1],
        vec![1.0],
    ] {
        assert!(Profile::new(&game, vec![row]).is_err());
    }
    assert!(Profile::new(&game, vec![]).is_err());
    assert!(profile.try_row(1).is_none());
    assert!(game.try_node(2).is_none());
}

#[test]
fn graph_rejects_nonfinite_terminal_and_inconsistent_own_reach() {
    let rows = vec![
        InfoRow {
            key: InfoKey {
                actor: 0,
                private_rank: Jack,
                public_rank: None,
                history: vec![],
            },
            actions: vec![Check, Bet],
        },
        InfoRow {
            key: InfoKey {
                actor: 0,
                private_rank: Jack,
                public_rank: None,
                history: vec![Check],
            },
            actions: vec![Fold, Call],
        },
    ];
    let deal = Deal {
        root: 2,
        probability: 1.0,
        private: [Jack, Queen, Jack],
        public: None,
        physical: [0, 1, u8::MAX],
    };
    let nodes = vec![
        Node::Terminal([0.0; 3]),
        Node::Decision {
            row: 1,
            children: vec![0, 0],
        },
        Node::Decision {
            row: 0,
            children: vec![1, 1],
        },
    ];
    assert!(Game::new(2, rows, nodes, vec![deal.clone()]).is_err());
    let mut nonfinite = deal;
    nonfinite.root = 0;
    assert!(
        Game::new(
            2,
            vec![],
            vec![Node::Terminal([f64::NAN, 0.0, 0.0])],
            vec![nonfinite]
        )
        .is_err()
    );
}
