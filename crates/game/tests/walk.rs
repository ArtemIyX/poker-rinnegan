use rinnegan_game::{
    Action, ActionError, ActionEvent, Chips, Phase, PublicEvent, PublicState, RawRules,
    ReplayError, Seat, Street, ValidatedRules, WalkTrace, apply,
};

const FOLDS: [Seat; 5] = [Seat::Utg, Seat::Hj, Seat::Co, Seat::Btn, Seat::Sb];
const RULES: &str = include_str!("../../../configs/rules/sixmax-v1.toml");

fn rules() -> ValidatedRules {
    let raw: RawRules = toml::from_str(RULES).expect("parse the public rules fixture");
    raw.validate().expect("validate the public rules fixture")
}

fn trace(rules: &ValidatedRules) -> WalkTrace {
    WalkTrace::record(
        rules,
        "milestone-01-walk",
        FOLDS.map(|seat| (seat, Action::Fold)),
    )
    .expect("record the canonical walk")
}

#[test]
fn walk() {
    let rules = rules();
    let initial = PublicState::new(&rules).expect("post blinds");

    let unchanged = initial.clone();
    let out_of_turn = apply(&initial, Seat::Hj, Action::Fold);
    assert_eq!(
        out_of_turn,
        Err(ActionError::WrongActor {
            expected: Seat::Utg,
            actual: Seat::Hj,
        })
    );
    assert_eq!(initial, unchanged);
    // The full engine now allows calls. Keep the independent before-image
    // check and prove an exact legal payment from the same genesis.
    let called = apply(&initial, Seat::Utg, Action::Call).expect("legal call");
    assert_eq!(called.snapshot().pot, Chips::new(250));
    assert_eq!(
        called.snapshot().commitments[Seat::Utg.index()],
        Chips::new(100)
    );
    assert_eq!(initial, unchanged);

    let mut live_states = vec![initial];
    for seat in FOLDS {
        let before = live_states.last().expect("genesis exists");
        let unchanged = before.clone();
        let after = apply(before, seat, Action::Fold).expect("legal fold");
        assert_eq!(before, &unchanged);
        live_states.push(after);
    }

    let expected_actors = [
        Some(Seat::Utg),
        Some(Seat::Hj),
        Some(Seat::Co),
        Some(Seat::Btn),
        Some(Seat::Sb),
        None,
    ];
    let expected_active = [
        [true, true, true, true, true, true],
        [true, true, true, false, true, true],
        [true, true, true, false, false, true],
        [true, true, true, false, false, false],
        [false, true, true, false, false, false],
        [false, false, true, false, false, false],
    ];
    let expected_stacks_before = [10_000, 9_950, 9_900, 10_000, 10_000, 10_000];
    let expected_stacks_final = [10_000, 9_950, 10_050, 10_000, 10_000, 10_000];
    let expected_commitments = [0, 50, 100, 0, 0, 0];
    let expected_net_final = [0, 50, 50, 0, 0, 0];

    // Independent literal oracle. Comparing two runs of the same code alone
    // would miss a common error in turn order, blind posting, or settlement.
    for (index, state) in live_states.iter().enumerate() {
        let snapshot = state.snapshot();
        assert_eq!(snapshot.phase.actor(), expected_actors[index]);
        assert_eq!(snapshot.active, expected_active[index]);
        assert_eq!(snapshot.street, Street::Preflop);
        assert_eq!(snapshot.rules, rules.fingerprint());
        assert_eq!(snapshot.commitments.map(Chips::get), expected_commitments);
        assert_eq!(snapshot.history.len(), index + usize::from(index == 5));
        for (sequence, event) in snapshot.history[..index].iter().enumerate() {
            let PublicEvent::Action(event) = event else {
                panic!("fold sequence contains a non-action");
            };
            assert_eq!(event.sequence, sequence as u32);
            assert_eq!(event.street, Street::Preflop);
            assert_eq!(event.actor, FOLDS[sequence]);
            assert_eq!(event.action, Action::Fold);
            assert_eq!(event.transfer, Chips::ZERO);
            assert_eq!(
                event.total_after_action.get(),
                if sequence == 4 { 50 } else { 0 }
            );
        }

        if index < 5 {
            assert_eq!(snapshot.stacks.map(Chips::get), expected_stacks_before);
            assert_eq!(
                snapshot.net_commitments.map(Chips::get),
                expected_commitments
            );
            assert_eq!(snapshot.pot.get(), 150);
            assert_eq!(state.utilities().expect("valid state"), None);
        } else {
            assert_eq!(snapshot.stacks.map(Chips::get), expected_stacks_final);
            assert_eq!(snapshot.net_commitments.map(Chips::get), expected_net_final);
            assert_eq!(snapshot.pot, Chips::ZERO);
            let Phase::Terminal { settlement } = &snapshot.phase else {
                panic!("final SB fold must settle immediately");
            };
            assert_eq!(snapshot.active, [false, false, true, false, false, false]);
            assert!(
                matches!(snapshot.history.last(), Some(PublicEvent::Settlement { settlement: recorded, .. }) if recorded == settlement)
            );
            assert_eq!(settlement.refunds.map(Chips::get), [0, 0, 50, 0, 0, 0]);
            assert_eq!(settlement.awards.map(Chips::get), [0, 0, 100, 0, 0, 0]);
            let utilities = state
                .utilities()
                .expect("valid settlement")
                .expect("terminal utilities");
            assert_eq!(utilities, [0, -50, 50, 0, 0, 0]);
            assert_eq!(utilities.iter().sum::<i64>(), 0);
        }

        assert_eq!(
            snapshot.stacks.iter().map(|chips| chips.get()).sum::<u64>() + snapshot.pot.get(),
            60_000
        );
    }

    let trace = trace(&rules);
    assert_eq!(trace.header.seat_map, Seat::ORDER);
    assert_eq!(trace.header.rules, rules.fingerprint());
    assert_eq!(trace.header.initial_stacks.map(Chips::get), [10_000; 6]);
    assert_eq!(
        trace.header.blind_postings.map(Chips::get),
        expected_commitments
    );

    let json = serde_json::to_string_pretty(&trace).expect("serialize trace");
    let restored: WalkTrace = serde_json::from_str(&json).expect("read trace back");
    assert_eq!(restored, trace);
    let archived: WalkTrace = serde_json::from_str(include_str!("fixtures/walk-v1.json"))
        .expect("decode original schema-one receipt");
    assert_eq!(
        trace, archived,
        "legacy wire fields and digests must match historical evidence"
    );
    assert_eq!(
        archived.replay(&rules).expect("replay archived walk"),
        live_states
    );
    let replayed = restored.replay(&rules).expect("replay from fresh state");
    assert_eq!(replayed, live_states);

    // Evidence capture uses this test's public JSON output, not a second
    // CLI path or generated fixture that could drift from the tested trace.
    println!("WALK_TRACE_BEGIN\n{json}\nWALK_TRACE_END");
}

#[test]
fn replay_rejects_tampered_events_and_states() {
    let rules = rules();
    let valid = trace(&rules);

    let mut bad_rules = valid.clone();
    bad_rules.header.rules = serde_json::from_str(&format!("\"{}\"", "0".repeat(64)))
        .expect("parse a distinct fingerprint");
    assert_eq!(bad_rules.replay(&rules), Err(ReplayError::Header("rules")));

    let mut bad_actor = valid.clone();
    bad_actor.steps[1].event.actor = Seat::Co;
    assert_eq!(
        bad_actor.replay(&rules),
        Err(ReplayError::Action {
            index: 1,
            source: ActionError::WrongActor {
                expected: Seat::Hj,
                actual: Seat::Co,
            },
        })
    );

    let mut bad_payment = valid.clone();
    bad_payment.steps[4].event.total_after_action = Chips::new(0);
    assert_eq!(
        bad_payment.replay(&rules),
        Err(ReplayError::Mismatch {
            index: 4,
            field: "total_after_action",
        })
    );
    bad_payment = valid.clone();
    bad_payment.steps[2].event.transfer = Chips::new(1);
    assert_eq!(
        bad_payment.replay(&rules),
        Err(ReplayError::Mismatch {
            index: 2,
            field: "transfer",
        })
    );

    let mut bad_snapshot = valid.clone();
    bad_snapshot.steps[3].state_after.pot = Chips::new(151);
    assert_eq!(
        bad_snapshot.replay(&rules),
        Err(ReplayError::Mismatch {
            index: 3,
            field: "pot",
        })
    );

    let mut bad_digest = valid.clone();
    bad_digest.steps[0].state_digest = "0".repeat(64);
    assert_eq!(
        bad_digest.replay(&rules),
        Err(ReplayError::Mismatch {
            index: 0,
            field: "state_digest",
        })
    );

    let mut truncated = valid.clone();
    truncated.steps.pop().expect("final fold");
    assert_eq!(
        truncated.replay(&rules),
        Err(ReplayError::Incomplete { events: 4 })
    );
    assert_eq!(
        WalkTrace::record(
            &rules,
            "incomplete-walk",
            FOLDS[..4].iter().copied().map(|seat| (seat, Action::Fold)),
        ),
        Err(ReplayError::Incomplete { events: 4 })
    );

    let terminal = valid.replay(&rules).expect("valid replay").pop().unwrap();
    let unchanged = terminal.clone();
    assert_eq!(
        apply(&terminal, Seat::Bb, Action::Fold),
        Err(ActionError::Terminal)
    );
    assert_eq!(terminal, unchanged);

    let mut extra = valid.clone();
    let mut step = extra.steps[4].clone();
    step.event = ActionEvent {
        sequence: 5,
        actor: Seat::Bb,
        ..step.event
    };
    extra.steps.push(step);
    assert_eq!(
        extra.replay(&rules),
        Err(ReplayError::Action {
            index: 5,
            source: ActionError::Terminal,
        })
    );
}

#[test]
fn rules_require_exact_sixmax_contract() {
    let mut raw = toml::from_str::<RawRules>(RULES).expect("rule fixture");
    raw.seats.swap(0, 1);
    assert!(raw.validate().is_err());

    let mut raw = toml::from_str::<RawRules>(RULES).expect("rule fixture");
    raw.small_blind = 51;
    assert!(raw.validate().is_err());

    let unknown = format!("{RULES}\nunrecognized = true\n");
    assert!(toml::from_str::<RawRules>(&unknown).is_err());
}
