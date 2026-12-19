use rinnegan_cfr::{
    Action, Deal, Game, InfoKey, InfoRow, Node, NodeId, Profile, Rank, average::ReachAverage,
    best_response, full, kuhn, leduc,
};

#[test]
fn average_own_reach_not_hidden_history_count() {
    let game = kuhn::game().unwrap();
    let empty = ReachAverage::new(&game);
    assert!(empty.denominators().iter().all(|value| *value == 0.0));
    for index in 0..game.rows().len() {
        assert!(empty.row(index).is_none());
        assert_eq!(empty.profile().unwrap().row(index), [0.5, 0.5]);
    }
    let mut trainer = full::FullTreeTrainer::new(&game);
    let initial = trainer.profile().unwrap();
    let expected_delta = full::full_tree_deltas(&game, &initial).unwrap();
    trainer.iterate().unwrap();
    assert_eq!(trainer.regrets(), expected_delta);
    assert!(
        trainer
            .regrets()
            .iter()
            .flatten()
            .any(|regret| *regret < 0.0)
    );
    for (index, row) in game.rows().iter().enumerate() {
        let own_reach = if row.key.actor == 0 && row.key.history == [Action::Check, Action::Bet] {
            0.5
        } else {
            1.0
        };
        assert_eq!(trainer.average().denominators()[index], own_reach);
        assert_eq!(trainer.average().numerators()[index], [own_reach * 0.5; 2]);
        assert_eq!(trainer.average().row(index).unwrap(), [0.5, 0.5]);
    }
}

// Intentionally incorrect decision rule for comparison: choose independently
// after seeing each complete hidden deal. Must exceed constrained equilibrium.
fn clairvoyant_value(game: &Game, profile: &Profile, seat: usize, id: NodeId) -> f64 {
    match game.node(id) {
        Node::Terminal(utilities) => utilities[seat],
        Node::Decision { row, children } if game.rows()[*row].key.actor == seat => children
            .iter()
            .map(|&child| clairvoyant_value(game, profile, seat, child))
            .fold(f64::NEG_INFINITY, f64::max),
        Node::Decision { row, children } => children
            .iter()
            .zip(profile.row(*row))
            .map(|(&child, p)| p * clairvoyant_value(game, profile, seat, child))
            .sum(),
    }
}

#[test]
fn best_response_cannot_see_other_cards() {
    let game = kuhn::game().unwrap();
    let equilibrium = kuhn::equilibrium(&game).unwrap();
    for seat in 0..2 {
        let legal = best_response::best_response(&game, &equilibrium, seat).unwrap();
        let cheating: f64 = game
            .deals()
            .iter()
            .map(|deal| deal.probability * clairvoyant_value(&game, &equilibrium, seat, deal.root))
            .sum();
        assert!(cheating > legal.utility + 0.1);
        for (row, selected) in game.rows().iter().zip(&legal.actions) {
            assert_eq!(selected.is_some(), row.key.actor == seat);
        }
    }
}

#[test]
fn malformed_regret_rows_rejected() {
    assert!(full::regret_matching(&[]).is_err());
    assert!(full::regret_matching(&[f64::NAN]).is_err());
    assert!(full::regret_matching(&[f64::INFINITY]).is_err());
    assert!(full::regret_matching(&[f64::MAX, f64::MAX]).is_err());
    assert!(full::unit_regrets(&[0.2, 0.3], &[0.0, 1.0]).is_err());
    assert!(full::unit_regrets(&[0.5, 0.5], &[f64::NAN, 1.0]).is_err());
    let game = kuhn::game().unwrap();
    assert!(full::profile_from_regrets(&game, &[]).is_err());

    let other = leduc::game().unwrap();
    assert!(full::full_tree_deltas(&game, &Profile::uniform(&other)).is_err());
}

#[test]
fn nonfinite_iteration_does_not_change_trainer_state() {
    // At uniform play these finite utilities produce finite ±MAX regrets.
    // The following strategy assigns mass one to the first action, making the
    // other action's instantaneous regret overflow. The whole update must fail.
    let game = Game::new(
        2,
        vec![InfoRow {
            key: InfoKey {
                actor: 0,
                private_rank: Rank::Jack,
                public_rank: None,
                history: vec![],
            },
            actions: vec![Action::Check, Action::Bet],
        }],
        vec![
            Node::Terminal([f64::MAX, -f64::MAX, 0.0]),
            Node::Terminal([-f64::MAX, f64::MAX, 0.0]),
            Node::Decision {
                row: 0,
                children: vec![0, 1],
            },
        ],
        vec![Deal {
            root: 2,
            probability: 1.0,
            private: [Rank::Jack, Rank::Queen, Rank::Jack],
            public: None,
            physical: [0, 1, 0],
        }],
    )
    .unwrap();
    let mut trainer = full::FullTreeTrainer::new(&game);
    trainer.iterate().unwrap();
    let regrets = trainer.regrets().to_vec();
    let numerator = trainer.average().numerators().to_vec();
    let denominator = trainer.average().denominators().to_vec();
    assert!(trainer.iterate().is_err());
    assert_eq!(trainer.iterations(), 1);
    assert_eq!(trainer.regrets(), regrets);
    assert_eq!(trainer.average().numerators(), numerator);
    assert_eq!(trainer.average().denominators(), denominator);
}

#[test]
fn leduc_full_tree_compatibility() {
    let game = leduc::game().unwrap();
    let mut trainer = full::FullTreeTrainer::new(&game);
    let expected = best_response::evaluate(&game, &trainer.profile().unwrap()).unwrap();
    let actual = trainer.iterate().unwrap();
    for (value, reference) in actual.iter().zip(expected) {
        assert!((value - reference).abs() <= 1e-12);
    }
    assert!(actual.iter().sum::<f64>().abs() <= 1e-12);
    let report = best_response::report(&game, &trainer.average().profile().unwrap()).unwrap();
    assert!(
        report
            .gains
            .iter()
            .all(|gain| gain.is_finite() && *gain >= -1e-12)
    );
    assert!(
        trainer
            .regrets()
            .iter()
            .flatten()
            .all(|value| value.is_finite())
    );
}
