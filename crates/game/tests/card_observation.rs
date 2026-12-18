use rinnegan_cards::{Card, Deal, RevealStage};
use rinnegan_game::{
    Action, ObservationError, PublicState, RawRules, Seat, ValidatedRules, apply, observe_actor,
    observe_cards,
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
