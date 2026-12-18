use rinnegan_cards::{Card, deal};
use rinnegan_game::{
    Action, ActionError, Chips, HandContext, Phase, PublicEvent, PublicState, RawRules,
    RoundFixture, Seat, Street, ValidatedRules, apply, legal_actions, reveal_next,
};

fn rules() -> ValidatedRules {
    let raw: RawRules =
        toml::from_str(include_str!("../../../configs/rules/sixmax-v1.toml")).unwrap();
    raw.validate().unwrap()
}

fn amounts(values: [u64; 6]) -> [Chips; 6] {
    values.map(Chips::new)
}

fn raise(total: u64) -> Action {
    Action::RaiseTo(Chips::new(total))
}

fn act(state: &PublicState, actor: Seat, action: Action) -> PublicState {
    assert!(legal_actions(state, actor).unwrap().contains(action));
    let before = state.clone();
    let next = apply(state, actor, action).unwrap();
    assert_eq!(*state, before, "the immutable predecessor was changed");
    assert_eq!(
        next.snapshot()
            .stacks
            .iter()
            .map(|chips| chips.get())
            .sum::<u64>()
            + next.snapshot().pot.get(),
        60_000
    );
    next
}

fn assert_rejected(state: &PublicState, actor: Seat, action: Action) {
    let before = state.clone();
    assert!(!legal_actions(state, actor).unwrap().contains(action));
    assert!(matches!(
        apply(state, actor, action),
        Err(ActionError::IllegalAction { .. })
    ));
    assert_eq!(*state, before);
}

fn context() -> HandContext {
    HandContext::new("phase04-seeded", deal(17, 0)).unwrap()
}

#[test]
fn limp_option() {
    let context = context();
    let mut state = PublicState::with_context(&rules(), &context).unwrap();
    assert_eq!(state.snapshot().pot, Chips::new(150));
    assert_eq!(state.snapshot().price, Chips::new(100));
    assert_eq!(state.snapshot().last_full_increment, Chips::new(100));
    assert_eq!(state.snapshot().pending, [true; 6]);

    for actor in [Seat::Utg, Seat::Hj, Seat::Co, Seat::Btn, Seat::Sb] {
        assert_eq!(state.snapshot().phase.actor(), Some(actor));
        let legal = legal_actions(&state, actor).unwrap();
        assert_eq!(
            legal.call_amount,
            Chips::new(if actor == Seat::Sb { 50 } else { 100 })
        );
        assert_rejected(&state, actor, Action::Check);
        state = act(&state, actor, Action::Call);
    }

    assert_eq!(state.snapshot().pot, Chips::new(600));
    assert_eq!(state.snapshot().commitments, amounts([100; 6]));
    assert_eq!(
        state.snapshot().pending,
        [false, false, true, false, false, false]
    );
    let bb = legal_actions(&state, Seat::Bb).unwrap();
    assert!(bb.can_check && bb.can_raise && bb.reopen);
    assert_eq!(bb.min_full_raise_to, Chips::new(200));
    assert_rejected(&state, Seat::Bb, Action::Fold);

    state = act(&state, Seat::Bb, Action::Check);
    assert!(matches!(
        state.snapshot().phase,
        Phase::Chance {
            next_street: Street::Flop
        }
    ));
    assert!(state.snapshot().board.is_empty());
    assert!(state.utilities().unwrap().is_none());

    state = reveal_next(&state, &context).unwrap();
    let snapshot = state.snapshot();
    assert_eq!(snapshot.street, Street::Flop);
    assert_eq!(snapshot.phase.actor(), Some(Seat::Sb));
    assert_eq!(
        snapshot
            .board
            .iter()
            .map(|card| card.id())
            .collect::<Vec<_>>(),
        [26, 42, 34]
    );
    assert_eq!(snapshot.pot, Chips::new(600));
    assert_eq!(snapshot.commitments, amounts([100; 6]));
    assert_eq!(snapshot.street_paid, amounts([0; 6]));
    assert_eq!(snapshot.price, Chips::ZERO);
    assert_eq!(snapshot.last_full_increment, Chips::new(100));
    assert_eq!(snapshot.last_acted_price, [None; 6]);
    assert_eq!(snapshot.pending, [true; 6]);
    assert!(reveal_next(&state, &context).is_err());
    println!(
        "PHASE04_LIMP={}",
        serde_json::to_string(state.snapshot()).unwrap()
    );

    // A matched all-in runout must not manufacture a betting actor.
    let mut all_in = PublicState::with_context(&rules(), &context).unwrap();
    all_in = act(&all_in, Seat::Utg, raise(10_000));
    all_in = act(&all_in, Seat::Hj, Action::Call);
    for seat in [Seat::Co, Seat::Btn, Seat::Sb, Seat::Bb] {
        all_in = act(&all_in, seat, Action::Fold);
    }
    for (street, count) in [(Street::Flop, 3), (Street::Turn, 4), (Street::River, 5)] {
        assert!(
            matches!(all_in.snapshot().phase, Phase::Chance { next_street } if next_street == street)
        );
        all_in = reveal_next(&all_in, &context).unwrap();
        assert_eq!(all_in.snapshot().board.len(), count);
        assert!(all_in.snapshot().phase.actor().is_none());
    }
    assert!(matches!(all_in.snapshot().phase, Phase::Showdown));

    // The last player with chips must respond to an outstanding wager but
    // cannot raise if the only opponent has exhausted their stack.
    let lone_responder = PublicState::from_round_fixture(
        &rules(),
        RoundFixture {
            street: Street::Flop,
            actor: Seat::Sb,
            board: [26, 42, 34].map(|id| Card::try_from(id).unwrap()).to_vec(),
            stacks: amounts([10_000, 10_000, 0, 10_000, 10_000, 10_000]),
            commitments: amounts([0, 0, 10_000, 0, 0, 0]),
            street_paid: amounts([0, 0, 50, 0, 0, 0]),
            active: [false, true, true, false, false, false],
            price: Chips::new(50),
            last_full_increment: Chips::new(100),
            pending: [false, true, false, false, false, false],
            last_acted_price: [None, None, Some(Chips::new(50)), None, None, None],
        },
    )
    .unwrap();
    let legal = legal_actions(&lone_responder, Seat::Sb).unwrap();
    assert!(legal.can_call && legal.can_fold && legal.reopen);
    assert!(!legal.can_raise && !legal.can_check);
    assert_rejected(&lone_responder, Seat::Sb, raise(150));
    let called = act(&lone_responder, Seat::Sb, Action::Call);
    assert!(matches!(
        called.snapshot().phase,
        Phase::Chance {
            next_street: Street::Turn
        }
    ));
}

fn short_stack_fixture(bb_stack: u64, hj_stack: u64) -> PublicState {
    let stacks = [10_000, 10_000, bb_stack, 10_000, hj_stack, 10_000];
    PublicState::from_round_fixture(
        &rules(),
        RoundFixture {
            street: Street::Flop,
            actor: Seat::Sb,
            board: [26, 42, 34].map(|id| Card::try_from(id).unwrap()).to_vec(),
            stacks: amounts(stacks),
            commitments: amounts(stacks.map(|stack| 10_000 - stack)),
            street_paid: amounts([0; 6]),
            active: [true; 6],
            price: Chips::ZERO,
            last_full_increment: Chips::new(100),
            pending: [true; 6],
            last_acted_price: [None; 6],
        },
    )
    .unwrap()
}

#[test]
fn cumulative_reopen() {
    let mut state = short_stack_fixture(140, 200);
    state = act(&state, Seat::Sb, raise(100));
    let bb = legal_actions(&state, Seat::Bb).unwrap();
    assert_eq!(bb.min_full_raise_to, Chips::new(200));
    assert_eq!(bb.max_raise_to, Chips::new(140));
    assert!(bb.can_short_all_in);
    assert!(!bb.contains(raise(139)));
    state = act(&state, Seat::Bb, raise(140));
    assert_eq!(state.snapshot().last_full_increment, Chips::new(100));
    state = act(&state, Seat::Utg, Action::Call);
    state = act(&state, Seat::Hj, raise(200));
    for seat in [Seat::Co, Seat::Btn] {
        state = act(&state, seat, Action::Fold);
    }
    let sb = legal_actions(&state, Seat::Sb).unwrap();
    assert!(sb.can_raise && sb.reopen);
    assert_eq!(sb.call_amount, Chips::new(100));
    assert_eq!(sb.min_full_raise_to, Chips::new(300));
    assert_eq!(
        state.snapshot().pending,
        [false, true, false, true, false, false]
    );
    assert_eq!(
        state.snapshot().last_acted_price[Seat::Sb.index()],
        Some(Chips::new(100))
    );
    assert_eq!(
        state.snapshot().last_acted_price[Seat::Utg.index()],
        Some(Chips::new(140))
    );
    let reopened = state.snapshot().clone();
    state = act(&state, Seat::Sb, Action::Call);
    let utg = legal_actions(&state, Seat::Utg).unwrap();
    assert!(!utg.can_raise && !utg.reopen);
    assert!(utg.can_fold && utg.can_call);
    assert_eq!(utg.call_amount, Chips::new(60));
    assert_rejected(&state, Seat::Utg, raise(300));
    println!(
        "PHASE04_REOPEN={}",
        serde_json::json!({"reopened":reopened,"subsequent":state.snapshot(),"sb_legal":sb,"utg_legal":utg})
    );

    // A short opening all-in uses a full blind increment above current price.
    // A player who checked at zero must wait for a cumulative 100 to reopen.
    let mut small = short_stack_fixture(40, 100);
    small = act(&small, Seat::Sb, Action::Check);
    small = act(&small, Seat::Bb, raise(40));
    let utg = legal_actions(&small, Seat::Utg).unwrap();
    assert_eq!(utg.min_full_raise_to, Chips::new(140));
    assert!(utg.reopen);
    small = act(&small, Seat::Utg, Action::Call);
    // Without a further short raise, a prior checker at zero faces only 40.
    let mut below_full = act(&small, Seat::Hj, Action::Call);
    for seat in [Seat::Co, Seat::Btn] {
        below_full = act(&below_full, seat, Action::Fold);
    }
    let sb = legal_actions(&below_full, Seat::Sb).unwrap();
    assert!(!sb.reopen && !sb.can_raise);
    assert_eq!(sb.call_amount, Chips::new(40));
    assert_rejected(&below_full, Seat::Sb, raise(140));

    small = act(&small, Seat::Hj, raise(100));
    for seat in [Seat::Co, Seat::Btn] {
        small = act(&small, seat, Action::Fold);
    }
    let sb = legal_actions(&small, Seat::Sb).unwrap();
    assert!(sb.reopen && sb.can_raise);
    assert_eq!(sb.min_full_raise_to, Chips::new(200));
    small = act(&small, Seat::Sb, Action::Call);
    let utg = legal_actions(&small, Seat::Utg).unwrap();
    assert!(!utg.reopen && !utg.can_raise);
    assert_eq!(utg.call_amount, Chips::new(60));

    // An undersized jam facing a higher price is a call, never a raise.
    let mut short_call = short_stack_fixture(40, 100);
    short_call = act(&short_call, Seat::Sb, raise(100));
    let bb = legal_actions(&short_call, Seat::Bb).unwrap();
    assert_eq!(bb.call_amount, Chips::new(40));
    assert!(!bb.can_raise);
    assert_rejected(&short_call, Seat::Bb, raise(40));
    short_call = act(&short_call, Seat::Bb, Action::Call);
    assert_eq!(short_call.snapshot().stacks[Seat::Bb.index()], Chips::ZERO);
    assert!(short_call.snapshot().active[Seat::Bb.index()]);
}

#[test]
fn invalid_raise() {
    let initial = PublicState::new(&rules()).unwrap();
    let state = act(&initial, Seat::Utg, raise(250));
    let legal = legal_actions(&state, Seat::Hj).unwrap();
    assert_eq!(state.snapshot().price, Chips::new(250));
    assert_eq!(state.snapshot().last_full_increment, Chips::new(150));
    assert_eq!(legal.min_full_raise_to, Chips::new(400));
    assert_rejected(&state, Seat::Hj, raise(399));
    assert_rejected(&state, Seat::Hj, raise(10_001));
    let before = state.snapshot().clone();
    assert_eq!(
        apply(&state, Seat::Co, Action::Call),
        Err(ActionError::WrongActor {
            expected: Seat::Hj,
            actual: Seat::Co
        })
    );
    assert_eq!(state.snapshot(), &before);
    let next = act(&state, Seat::Hj, raise(400));
    assert_eq!(next.snapshot().price, Chips::new(400));
    assert_eq!(next.snapshot().last_full_increment, Chips::new(150));
    assert_eq!(next.snapshot().pot, Chips::new(800));
    assert!(matches!(next.snapshot().history.last(),
        Some(PublicEvent::Action(event)) if event.actor == Seat::Hj
            && event.transfer == Chips::new(400) && event.total_after_action == Chips::new(400)));
    println!(
        "PHASE04_RAISE={}",
        serde_json::json!({"before":before,"legal":legal,"after":next.snapshot()})
    );
}
