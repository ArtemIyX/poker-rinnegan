use rinnegan_cards::{Card, Deal, RevealStage};
use rinnegan_game::{
    Action, ActionError, Chips, HandContext, ObservationError, Phase, PublicState, RawRules,
    RoundFixture, Seat, Street, ValidatedRules, apply, observe_actor, observe_cards, reveal_next,
};
use serde_json::json;

const HOLES: [[u8; 2]; 6] = [[5, 11], [0, 6], [1, 7], [2, 8], [3, 9], [4, 10]];
const BOARD: [u8; 5] = [12, 13, 14, 15, 16];
const STAGES: [(RevealStage, usize); 4] = [
    (RevealStage::Preflop, 0),
    (RevealStage::Flop, 3),
    (RevealStage::Turn, 4),
    (RevealStage::River, 5),
];

fn rules() -> ValidatedRules {
    let raw: RawRules =
        toml::from_str(include_str!("../../../configs/rules/sixmax-v1.toml")).unwrap();
    raw.validate().unwrap()
}

fn fixture() -> Deal {
    Deal::from_ids(HOLES, BOARD).unwrap()
}

#[test]
fn reveal_prefix_is_owned_and_contains_only_visible_cards() {
    let observations = {
        let deal = fixture();
        STAGES.map(|(stage, _)| observe_cards(&deal, Seat::Hj, stage).unwrap())
    }; // The source deal has been dropped.

    for (observation, (_, visible_count)) in observations.iter().zip(STAGES) {
        assert_eq!(observation.seat(), Seat::Hj);
        assert_eq!(observation.hole_cards().map(Card::id), [3, 9]);
        let visible_ids: Vec<u8> = observation.board().iter().map(|card| card.id()).collect();
        assert_eq!(visible_ids, BOARD[..visible_count]);

        // Exact serialized fields independently exclude opponent cards, RNG
        // seed, deal references, and any unrevealed runout.
        assert_eq!(
            serde_json::to_value(observation).unwrap(),
            json!({"seat": "HJ", "hole_cards": [3, 9], "board": visible_ids})
        );
    }

    for seat in Seat::ORDER {
        let projected = observe_cards(&fixture(), seat, RevealStage::River).unwrap();
        assert_eq!(projected.hole_cards().map(Card::id), HOLES[seat.index()]);
    }

    println!(
        "PHASE02_VISIBILITY={}",
        serde_json::to_string(&observations).unwrap()
    );
}

#[test]
fn hidden_cards_cannot_change_visible_observation() {
    let original = fixture();
    for (index, (stage, visible_count)) in STAGES.into_iter().enumerate() {
        let mut holes = HOLES;
        // Replace the opponent's pair with undealt cards.
        holes[Seat::Bb.index()] = [30, 31];

        let mut board = BOARD;
        // Replace only future board cards. The resulting deal stays unique.
        for (offset, card) in board[visible_count..].iter_mut().enumerate() {
            *card = 20 + offset as u8;
        }
        let changed = Deal::from_ids(holes, board).unwrap();

        let before = observe_cards(&original, Seat::Hj, stage).unwrap();
        let after = observe_cards(&changed, Seat::Hj, stage).unwrap();
        assert_eq!(before, after);
        assert_eq!(
            serde_json::to_vec(&before).unwrap(),
            serde_json::to_vec(&after).unwrap(),
            "private information changed the visible byte representation"
        );

        if let Some((next_stage, _)) = STAGES.get(index + 1) {
            let before = observe_cards(&original, Seat::Hj, *next_stage).unwrap();
            let after = observe_cards(&changed, Seat::Hj, *next_stage).unwrap();
            assert_ne!(
                before, after,
                "a newly revealed changed card must be visible"
            );
        }
    }
}

#[test]
fn preflop_adapter_checks_actor_and_rejects_terminal() {
    let deal = fixture();
    let mut state = PublicState::new(&rules()).unwrap();
    let unchanged = state.clone();
    assert_eq!(
        observe_actor(&state, &deal, Seat::Hj),
        Err(ObservationError::WrongActor {
            expected: Seat::Utg,
            actual: Seat::Hj,
        })
    );

    let observation = observe_actor(&state, &deal, Seat::Utg).unwrap();
    assert_eq!(observation.public(), state.snapshot());
    assert_eq!(observation.cards().seat(), Seat::Utg);
    assert_eq!(observation.cards().hole_cards().map(Card::id), [2, 8]);
    assert!(observation.cards().board().is_empty());
    assert_eq!(state, unchanged);
    assert_eq!(
        serde_json::to_value(&observation).unwrap(),
        json!({
            "public": state.snapshot(),
            "cards": {"seat": "UTG", "hole_cards": [2, 8], "board": []}
        })
    );

    state = apply(&state, Seat::Utg, Action::Fold).unwrap();
    let observation = observe_actor(&state, &deal, Seat::Hj).unwrap();
    assert_eq!(observation.public().history.len(), 1);
    assert_eq!(observation.cards().hole_cards().map(Card::id), [3, 9]);
    assert!(observation.cards().board().is_empty());
    assert_eq!(
        observe_actor(&state, &deal, Seat::Utg),
        Err(ObservationError::WrongActor {
            expected: Seat::Hj,
            actual: Seat::Utg,
        })
    );

    for actor in [Seat::Hj, Seat::Co, Seat::Btn, Seat::Sb] {
        state = apply(&state, actor, Action::Fold).unwrap();
    }
    for seat in Seat::ORDER {
        assert_eq!(
            observe_actor(&state, &deal, seat),
            Err(ObservationError::Terminal)
        );
    }
    assert_eq!(state.utilities().unwrap(), Some([0, -50, 50, 0, 0, 0]));
}

fn close_round(mut state: PublicState) -> PublicState {
    while let Phase::Betting { actor } = state.snapshot().phase {
        let legal = rinnegan_game::legal_actions(&state, actor).unwrap();
        let action = if legal.can_check {
            Action::Check
        } else {
            Action::Call
        };
        state = apply(&state, actor, action).unwrap();
    }
    state
}

fn reach(context: &HandContext, street: Street) -> PublicState {
    let mut state = PublicState::with_context(&rules(), context).unwrap();
    while state.snapshot().street != street {
        state = close_round(state);
        state = reveal_next(&state, context).unwrap();
    }
    state
}

#[test]
fn bound_postflop_observation_excludes_hidden_cards() {
    let original = HandContext::new("hidden-swap", fixture()).unwrap();
    let mut receipts = Vec::new();
    for street in [Street::Preflop, Street::Flop, Street::Turn, Street::River] {
        let mut holes = HOLES;
        holes[Seat::Hj.index()] = [30, 31];
        let mut board = BOARD;
        for (index, card) in board[street.visible_count()..].iter_mut().enumerate() {
            *card = 20 + index as u8;
        }
        let changed =
            HandContext::new("hidden-swap", Deal::from_ids(holes, board).unwrap()).unwrap();
        let original_state = reach(&original, street);
        let changed_state = reach(&changed, street);
        assert_eq!(original_state.snapshot(), changed_state.snapshot());
        let actor = original_state.snapshot().phase.actor().unwrap();
        let before = observe_actor(&original_state, original.deal(), actor).unwrap();
        let after = observe_actor(&changed_state, changed.deal(), actor).unwrap();
        assert_eq!(before, after);
        assert_eq!(
            serde_json::to_vec(&before).unwrap(),
            serde_json::to_vec(&after).unwrap()
        );
        assert_eq!(
            before.cards().board(),
            original_state.snapshot().board.as_slice()
        );
        assert_eq!(
            observe_actor(&original_state, changed.deal(), actor),
            Err(ObservationError::State(ActionError::ContextMismatch))
        );
        receipts.push(before);

        if let Some(next) = street.next() {
            let original_next = reach(&original, next);
            let changed_next = reach(&changed, next);
            let actor = original_next.snapshot().phase.actor().unwrap();
            assert_ne!(
                observe_actor(&original_next, original.deal(), actor).unwrap(),
                observe_actor(&changed_next, changed.deal(), actor).unwrap()
            );
        }
    }

    let chance = close_round(reach(&original, Street::Preflop));
    let wrong_id = HandContext::new("wrong-id", original.deal().clone()).unwrap();
    assert_eq!(
        reveal_next(&chance, &wrong_id),
        Err(ActionError::ContextMismatch)
    );
    let wrong_deal = HandContext::new(
        "hidden-swap",
        Deal::from_ids(HOLES, [40, 41, 42, 43, 44]).unwrap(),
    )
    .unwrap();
    assert_eq!(
        reveal_next(&chance, &wrong_deal),
        Err(ActionError::ContextMismatch)
    );
    assert_eq!(
        observe_actor(&chance, original.deal(), Seat::Sb),
        Err(ObservationError::NotBetting)
    );
    println!(
        "PHASE04_BOUND_VISIBILITY={}",
        serde_json::to_string(&receipts).unwrap()
    );
}

#[test]
fn unbound_postflop_fixture_cannot_authorize_cards() {
    let state = PublicState::from_round_fixture(
        &rules(),
        RoundFixture {
            street: Street::Flop,
            actor: Seat::Sb,
            board: fixture().board()[..3].to_vec(),
            stacks: [Chips::new(9900); 6],
            commitments: [Chips::new(100); 6],
            street_paid: [Chips::ZERO; 6],
            active: [true; 6],
            price: Chips::ZERO,
            last_full_increment: Chips::new(100),
            pending: [true; 6],
            last_acted_price: [None; 6],
        },
    )
    .unwrap();
    assert_eq!(
        observe_actor(&state, &fixture(), Seat::Sb),
        Err(ObservationError::State(ActionError::ContextMismatch))
    );
}
