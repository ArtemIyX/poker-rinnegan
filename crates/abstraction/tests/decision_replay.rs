use rinnegan_abstraction::{CardInput, MenuDigest, MenuError, MenuId};
use rinnegan_cards::Deal;
use rinnegan_game::{
    Action, Chips, HandContext, Phase, PublicEvent, PublicState, RawRules, Seat, Snapshot, Street,
    ValidatedRules, apply, legal_actions, observe_actor, reveal_next,
};
use serde_json::{Value, json};

const MENUS: [MenuId; 2] = [MenuId::SmallV1, MenuId::WideV1];

fn rules() -> ValidatedRules {
    toml::from_str::<RawRules>(include_str!("../../../configs/rules/sixmax-v1.toml"))
        .unwrap()
        .validate()
        .unwrap()
}

fn context(swapped: bool) -> HandContext {
    let mut holes = [[0, 1], [4, 5], [8, 9], [12, 13], [16, 17], [20, 21]];
    let mut board = [32, 36, 40, 44, 48];
    if swapped {
        // BTN's unrevealed card exchanges with the river; BB's view is identical.
        std::mem::swap(&mut holes[Seat::Btn.index()][1], &mut board[4]);
    }
    HandContext::new(
        if swapped { "hidden-swap" } else { "original" },
        Deal::from_ids(holes, board).unwrap(),
    )
    .unwrap()
}

fn raise(total: u64) -> Action {
    Action::RaiseTo(Chips::new(total))
}

#[derive(Clone, Copy)]
enum Play {
    Act(Seat, Action),
    Reveal(Street),
}

enum Input {
    ActionOrdinal {
        actor: Seat,
        digest: MenuDigest,
        ordered_actions: Vec<Action>,
        ordinal: usize,
    },
    StreetTransition {
        street: Street,
    },
}

struct Step {
    input: Input,
    event: PublicEvent,
    resulting_public: Snapshot,
}

impl Step {
    fn evidence(&self) -> Value {
        let input = match &self.input {
            Input::ActionOrdinal {
                actor,
                digest,
                ordered_actions,
                ordinal,
            } => json!({
                "kind": "action_ordinal",
                "actor": actor,
                "menu_digest": digest.to_string(),
                "ordered_actions": ordered_actions,
                "ordinal": ordinal,
            }),
            Input::StreetTransition { street } => json!({
                "kind": "street_transition",
                "street": street,
            }),
        };
        json!({
            "input": input,
            "event": self.event,
            "resulting_public": self.resulting_public,
        })
    }
}

/// Fixed demonstration expectations at the four material decisions; remaining
/// intermediate decisions are still recorded and every candidate is validated.
fn check_demo(menu: MenuId, parent: &Snapshot, actor: Seat, actual: &[Action]) {
    use Action::{Call, Check, Fold};
    let (pot, expected) = match (parent.street, actor, parent.price.get(), menu) {
        (Street::Preflop, Seat::Utg, 100, MenuId::SmallV1) => {
            (150, vec![Fold, Call, raise(250), raise(10_000)])
        }
        (Street::Preflop, Seat::Utg, 100, MenuId::WideV1) => {
            (150, vec![Fold, Call, raise(250), raise(300), raise(10_000)])
        }
        (Street::Preflop, Seat::Hj, 250, MenuId::SmallV1) => {
            (400, vec![Fold, Call, raise(900), raise(10_000)])
        }
        (Street::Preflop, Seat::Hj, 250, MenuId::WideV1) => {
            (400, vec![Fold, Call, raise(738), raise(900), raise(10_000)])
        }
        (Street::Preflop, Seat::Co, 900, MenuId::SmallV1) => {
            (1_300, vec![Fold, Call, raise(10_000)])
        }
        (Street::Preflop, Seat::Co, 900, MenuId::WideV1) => {
            (1_300, vec![Fold, Call, raise(3_100), raise(10_000)])
        }
        (Street::Flop, Seat::Bb, 0, MenuId::SmallV1) => {
            (550, vec![Check, raise(275), raise(9_750)])
        }
        (Street::Flop, Seat::Bb, 0, MenuId::WideV1) => {
            (550, vec![Check, raise(275), raise(550), raise(9_750)])
        }
        _ => return,
    };
    assert_eq!(parent.pot.get(), pot);
    assert_eq!(
        actual,
        expected,
        "demonstration ordered menu (including half-up rounding): {menu:?}, {actor:?}, pot {}",
        parent.pot.get()
    );
}

fn genesis(context: &HandContext) -> PublicState {
    PublicState::with_context(&rules(), context).unwrap()
}

fn record(menu: MenuId, context: &HandContext, plays: &[Play]) -> Vec<Step> {
    let mut state = genesis(context);
    let mut steps = Vec::with_capacity(plays.len());

    for play in plays {
        let parent = state.clone();
        let (input, next) = match *play {
            Play::Act(actor, choice) => {
                let snapshot = parent.snapshot();
                assert_eq!(snapshot.phase.actor(), Some(actor));
                let decision = menu.generate(&parent, actor).unwrap();
                check_demo(menu, snapshot, actor, decision.actions());

                let legal = legal_actions(&parent, actor).unwrap();
                for &action in decision.actions() {
                    assert!(legal.contains(action));
                    let candidate = apply(&parent, actor, action).unwrap();
                    assert!(matches!(
                        candidate.snapshot().history.get(snapshot.history.len()),
                        Some(PublicEvent::Action(event)) if event.action == action
                    ));
                    assert_eq!(parent, state, "candidate mutated immutable parent");
                }

                let ordinal = decision
                    .actions()
                    .iter()
                    .position(|&action| action == choice)
                    .expect("scripted action must belong to generated menu");
                let digest = decision.digest();
                assert_eq!(digest, menu.digest());
                let resolved = decision.resolve(digest, ordinal).unwrap();
                assert_eq!(resolved, choice);

                (
                    Input::ActionOrdinal {
                        actor,
                        digest,
                        ordered_actions: decision.actions().to_vec(),
                        ordinal,
                    },
                    apply(&parent, actor, resolved).unwrap(),
                )
            }
            Play::Reveal(street) => {
                assert!(matches!(
                    parent.snapshot().phase,
                    Phase::Chance { next_street } if next_street == street
                ));
                (
                    Input::StreetTransition { street },
                    reveal_next(&parent, context).unwrap(),
                )
            }
        };
        assert_eq!(parent, state);
        steps.push(Step {
            input,
            event: next.snapshot().history.last().unwrap().clone(),
            resulting_public: next.snapshot().clone(),
        });
        state = next;
    }

    steps
}

/// Replay the ordinal against the original menu definition and compare the
/// full state, including recomputed transfers and ordered public event history.
fn replay(menu: MenuId, context: &HandContext, steps: &[Step]) -> PublicState {
    let mut state = genesis(context);
    for step in steps {
        let next = match &step.input {
            Input::ActionOrdinal {
                actor,
                digest,
                ordered_actions,
                ordinal,
            } => {
                let decision = menu.generate(&state, *actor).unwrap();
                // The resolver rejects a digest mismatch before indexing.
                let action = decision.resolve(*digest, *ordinal).unwrap();
                assert_eq!(
                    decision.actions(),
                    ordered_actions,
                    "ordered actions differ under definition {digest}"
                );
                apply(&state, *actor, action).unwrap()
            }
            Input::StreetTransition { street } => {
                assert!(matches!(
                    state.snapshot().phase,
                    Phase::Chance { next_street } if next_street == *street
                ));
                reveal_next(&state, context).unwrap()
            }
        };
        assert_eq!(next.snapshot().history.last(), Some(&step.event));
        assert_eq!(next.snapshot(), &step.resulting_public);
        state = next;
    }
    state
}

#[test]
fn decision_replay() {
    let original = context(false);
    let swapped = context(true);
    let branch_a = [
        Play::Act(Seat::Utg, raise(250)),
        Play::Act(Seat::Hj, raise(900)),
        Play::Act(Seat::Co, raise(10_000)),
    ];
    let branch_b = [
        Play::Act(Seat::Utg, raise(250)),
        Play::Act(Seat::Hj, Action::Fold),
        Play::Act(Seat::Co, Action::Fold),
        Play::Act(Seat::Btn, Action::Fold),
        Play::Act(Seat::Sb, Action::Fold),
        Play::Act(Seat::Bb, Action::Call),
        Play::Reveal(Street::Flop),
        Play::Act(Seat::Bb, raise(275)),
    ];

    let mut branches = Vec::with_capacity(MENUS.len());
    let mut shared_public = None;
    for menu in MENUS {
        let a = record(menu, &original, &branch_a);
        let b = record(menu, &original, &branch_b);

        let after_a = replay(menu, &original, &a);
        let after_b = replay(menu, &original, &b);
        for (result, expected) in [
            (&after_a, &[250, 900, 10_000][..]),
            (&after_b, &[250, 0, 0, 0, 0, 150, 275][..]),
        ] {
            let transfers: Vec<_> = result
                .snapshot()
                .history
                .iter()
                .filter_map(|event| match event {
                    PublicEvent::Action(action) => Some(action.transfer.get()),
                    _ => None,
                })
                .collect();
            assert_eq!(transfers, expected);
        }
        let public = (after_a.snapshot().clone(), after_b.snapshot().clone());
        if let Some(expected) = &shared_public {
            assert_eq!(expected, &public);
        } else {
            shared_public = Some(public);
        }

        // A digest belonging to the other definition cannot resolve any index.
        let other = if menu == MenuId::SmallV1 {
            MenuId::WideV1
        } else {
            MenuId::SmallV1
        };
        let initial = menu.generate(&genesis(&original), Seat::Utg).unwrap();
        for ordinal in [0, usize::MAX] {
            assert_eq!(
                initial.resolve(other.digest(), ordinal),
                Err(MenuError::DigestMismatch {
                    expected: other.digest(),
                    actual: menu.digest(),
                    actions: initial.actions().to_vec(),
                })
            );
        }
        assert_eq!(
            initial.resolve(menu.digest(), usize::MAX),
            Err(MenuError::InvalidOrdinal {
                ordinal: usize::MAX,
                actions: initial.actions().to_vec(),
            })
        );

        // Both independently bound contexts produce the same public path through
        // the flop decision, and the same visible bytes through observe_actor.
        let flop = replay(menu, &original, &b[..b.len() - 1]);
        let hidden_flop = replay(menu, &swapped, &b[..b.len() - 1]);
        assert_eq!(flop.snapshot(), hidden_flop.snapshot());
        let before_menu = menu.generate(&flop, Seat::Bb).unwrap();
        let hidden_menu = menu.generate(&hidden_flop, Seat::Bb).unwrap();
        assert_eq!(before_menu.actions(), hidden_menu.actions());
        assert_eq!(before_menu.digest(), hidden_menu.digest());

        let visible = observe_actor(&flop, original.deal(), Seat::Bb).unwrap();
        let hidden_visible = observe_actor(&hidden_flop, swapped.deal(), Seat::Bb).unwrap();
        let input = CardInput::try_from(&visible).unwrap();
        let hidden_input = CardInput::try_from(&hidden_visible).unwrap();
        assert_eq!(input.preflop_class(), hidden_input.preflop_class());
        assert_eq!(
            input.canonical().as_bytes(),
            hidden_input.canonical().as_bytes()
        );
        assert!(observe_actor(&flop, swapped.deal(), Seat::Bb).is_err());
        assert_eq!(replay(menu, &swapped, &b).snapshot(), after_b.snapshot());

        branches.push(json!({
            "menu": menu.name(),
            "menu_digest": menu.digest().to_string(),
            "branch_a": a.iter().map(Step::evidence).collect::<Vec<_>>(),
            "branch_b": b.iter().map(Step::evidence).collect::<Vec<_>>(),
            "digest_mismatch_rejected_before_index": true,
            "hidden_swap": {
                "menu_actions": before_menu.actions(),
                "preflop_class": input.preflop_class().id(),
                "canonical_flop_bytes": input.canonical().as_bytes(),
                "wrong_deal_rejected": true,
            },
        }));
    }

    println!("DECISION_REPLAY={}", json!({"menus": branches}));
}
