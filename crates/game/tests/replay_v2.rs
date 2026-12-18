use rinnegan_cards::deal;
use rinnegan_game::{
    Action, ActionError, Chips, HandContext, HandTrace, Phase, PublicEvent, RawRules, ReplayError,
    Seat, ValidatedRules,
};

fn rules() -> ValidatedRules {
    let raw: RawRules =
        toml::from_str(include_str!("../../../configs/rules/sixmax-v1.toml")).unwrap();
    raw.validate().unwrap()
}

fn limp_actions() -> Vec<(Seat, Action)> {
    let mut actions = vec![
        (Seat::Utg, Action::Call),
        (Seat::Hj, Action::Call),
        (Seat::Co, Action::Call),
        (Seat::Btn, Action::Call),
        (Seat::Sb, Action::Call),
        (Seat::Bb, Action::Check),
    ];
    for _ in 0..3 {
        for seat in [Seat::Sb, Seat::Bb, Seat::Utg, Seat::Hj, Seat::Co, Seat::Btn] {
            actions.push((seat, Action::Check));
        }
    }
    actions
}

#[test]
fn complete_trace_rejects_corruption() {
    let rules = rules();
    let context = HandContext::new("reference-showdown", deal(17, 0)).unwrap();
    let trace = HandTrace::record(&rules, &context, limp_actions()).unwrap();
    let json = serde_json::to_string(&trace).unwrap();
    let decoded: HandTrace = serde_json::from_str(&json).unwrap();
    assert_eq!(trace, decoded);
    let states = decoded.replay(&rules, &context).unwrap();
    assert_eq!(states.len(), trace.steps.len() + 1);
    assert_eq!(
        states.last().unwrap().utilities().unwrap(),
        Some([500, -100, -100, -100, -100, -100])
    );
    assert!(matches!(
        states.last().unwrap().snapshot().phase,
        Phase::Terminal { .. }
    ));

    let mut corrupted = trace.clone();
    let PublicEvent::Action(action) = &mut corrupted.steps[0].events[0] else {
        panic!("expected action");
    };
    action.actor = Seat::Hj;
    assert_eq!(
        corrupted.replay(&rules, &context),
        Err(ReplayError::Action {
            index: 0,
            source: ActionError::WrongActor {
                expected: Seat::Utg,
                actual: Seat::Hj
            },
        })
    );

    let mut corrupted = trace.clone();
    let PublicEvent::Action(action) = &mut corrupted.steps[0].events[0] else {
        panic!("expected action");
    };
    action.transfer = Chips::new(0);
    assert_eq!(
        corrupted.replay(&rules, &context),
        Err(ReplayError::Mismatch {
            index: 0,
            field: "transfer",
        })
    );

    let mut corrupted = trace.clone();
    let PublicEvent::Action(action) = &mut corrupted.steps[0].events[0] else {
        panic!("expected action");
    };
    action.total_after_action = Chips::new(99);
    assert_eq!(
        corrupted.replay(&rules, &context),
        Err(ReplayError::Mismatch {
            index: 0,
            field: "total_after_action",
        })
    );

    let mut corrupted = trace.clone();
    let reveal_index = corrupted
        .steps
        .iter()
        .position(|step| matches!(step.events[0], PublicEvent::Reveal { .. }))
        .unwrap();
    let PublicEvent::Reveal { board, .. } = &mut corrupted.steps[reveal_index].events[0] else {
        panic!("expected reveal");
    };
    board.swap(0, 1);
    assert_eq!(
        corrupted.replay(&rules, &context),
        Err(ReplayError::Mismatch {
            index: reveal_index,
            field: "board",
        })
    );

    let mut corrupted = trace.clone();
    corrupted.steps[0].state_after.pending[0] = !corrupted.steps[0].state_after.pending[0];
    assert_eq!(
        corrupted.replay(&rules, &context),
        Err(ReplayError::Mismatch {
            index: 0,
            field: "pending",
        })
    );

    let mut corrupted = trace.clone();
    corrupted.steps[0].state_digest = "0".repeat(64);
    assert_eq!(
        corrupted.replay(&rules, &context),
        Err(ReplayError::Mismatch {
            index: 0,
            field: "state_digest",
        })
    );

    let mut corrupted = trace.clone();
    let last_index = corrupted.steps.len() - 1;
    let PublicEvent::Settlement { settlement, .. } = &mut corrupted.steps[last_index].events[0]
    else {
        panic!("expected settlement");
    };
    settlement.awards[0] = Chips::ZERO;
    assert_eq!(
        corrupted.replay(&rules, &context),
        Err(ReplayError::Mismatch {
            index: last_index,
            field: "settlement",
        })
    );

    let wrong_context = HandContext::new("wrong-reference", deal(17, 0)).unwrap();
    assert_eq!(
        trace.replay(&rules, &wrong_context),
        Err(ReplayError::Header("deal_id"))
    );
    let mut corrupted = trace.clone();
    corrupted.header.rules = serde_json::from_str(&format!("\"{}\"", "0".repeat(64))).unwrap();
    assert_eq!(
        corrupted.replay(&rules, &context),
        Err(ReplayError::Header("rules"))
    );

    let mut incomplete = trace.clone();
    incomplete.steps.truncate(reveal_index);
    assert_eq!(
        incomplete.replay(&rules, &context),
        Err(ReplayError::Incomplete {
            events: reveal_index
        })
    );
    let mut incomplete = trace.clone();
    incomplete.steps.pop();
    assert_eq!(
        incomplete.replay(&rules, &context),
        Err(ReplayError::Incomplete { events: last_index })
    );

    let mut extra = trace.clone();
    extra.steps.push(trace.steps[0].clone());
    assert_eq!(
        extra.replay(&rules, &context),
        Err(ReplayError::Action {
            index: trace.steps.len(),
            source: ActionError::Terminal,
        })
    );
}

#[test]
fn terminal_fold_requires_explicit_atomic_award() {
    let rules = rules();
    let context = HandContext::new("reference-walk", deal(17, 0)).unwrap();
    let actions =
        [Seat::Utg, Seat::Hj, Seat::Co, Seat::Btn, Seat::Sb].map(|seat| (seat, Action::Fold));
    let trace = HandTrace::record(&rules, &context, actions).unwrap();
    assert_eq!(trace.steps.len(), 5);
    assert_eq!(trace.steps.last().unwrap().events.len(), 2);
    assert!(matches!(
        trace.steps[4].events[1],
        PublicEvent::Settlement { .. }
    ));
    let states = trace.replay(&rules, &context).unwrap();
    assert_eq!(
        states.last().unwrap().utilities().unwrap(),
        Some([0, -50, 50, 0, 0, 0])
    );

    let mut missing = trace.clone();
    missing.steps[4].events.pop();
    assert_eq!(
        missing.replay(&rules, &context),
        Err(ReplayError::Mismatch {
            index: 5,
            field: "events"
        })
    );
}
