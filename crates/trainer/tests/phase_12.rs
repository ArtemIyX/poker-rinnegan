use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
    cache::AssignmentCache,
};
use rinnegan_game::{Action, HandContext, PublicState, Seat};
use rinnegan_trainer::{
    DecisionKey, Row, RunIdentity, RunLimits, SerialRun, adapter,
    digest::logical_digest,
    map::{self, DeltaRow},
};
use serde_json::json;
use std::{collections::BTreeMap, sync::OnceLock};

fn model() -> &'static VerifiedArtifact {
    static MODEL: OnceLock<VerifiedArtifact> = OnceLock::new();
    MODEL.get_or_init(|| {
        let directory = tempfile::tempdir().unwrap();
        build_artifact(
            &directory.path().join("manifest.json"),
            ArtifactSpec {
                seed: 17,
                buckets: [4; 3],
                training_count: 128,
                held_out_count: 32,
                card_budget_bytes: 8 << 20,
            },
        )
        .unwrap()
    })
}

fn run(limits: RunLimits) -> SerialRun {
    SerialRun::new(
        RunIdentity {
            experiment: [1; 32],
            rules: *adapter::reference_rules().unwrap().fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            artifact: model().identity(),
            seed: 17,
            stop_after_passes: 120,
        },
        limits,
    )
    .unwrap()
}

#[test]
fn rotation() {
    let rules = adapter::reference_rules().unwrap();
    let mut run = run(RunLimits::default());
    let mut cache = AssignmentCache::new(run.limits.cache_bytes).unwrap();
    let mut passes = Vec::new();
    for pass in 0..12 {
        let report = run.run_pass(&rules, model(), &mut cache, true).unwrap();
        assert_eq!(report.target, Seat::ORDER[pass % 6]);
        for event in &report.trace {
            if let rinnegan_trainer::serial::TraceEvent::Terminal { utilities, .. } = event {
                assert_eq!(utilities.iter().sum::<i64>(), 0);
            }
        }
        passes.push(json!({"pass": report.pass,"target":report.target,"trace_digest":report.trace_digest,"counters":report.counters}));
    }
    assert_eq!(run.seat_passes, [2; 6]);
    assert!(run.counters.terminals >= 12);
    println!(
        "PHASE12_ROTATION={}",
        json!({"passes":passes,"seat_passes":run.seat_passes,"digest":logical_digest(&run).unwrap()})
    );
}

#[test]
fn read_miss() {
    let rules = adapter::reference_rules().unwrap();
    let original = run(RunLimits::default());
    let context = HandContext::new("root-read", original.next_deal()).unwrap();
    let state = PublicState::with_context(&rules, &context).unwrap();
    let mut cache = AssignmentCache::new(0).unwrap();
    let actor = state.snapshot().phase.actor().unwrap();
    let key = adapter::decision_key(&state, &context, actor, &[], model(), &mut cache).unwrap();
    let actions = MenuId::SmallV1
        .generate(&state, actor)
        .unwrap()
        .actions()
        .to_vec();
    let store = BTreeMap::new();
    let (policy, miss) = map::policy(&store, &key, &actions).unwrap();
    assert!(miss && store.is_empty());
    assert_eq!(policy, vec![1.0 / actions.len() as f64; actions.len()]);
    let q: Vec<_> = (0..actions.len()).map(|i| i as f64 * 10.0).collect();
    let independent_mean = q.iter().sum::<f64>() / q.len() as f64;
    let independent_delta = q
        .iter()
        .map(|value| value - independent_mean)
        .collect::<Vec<_>>();
    let update = DeltaRow {
        key: key.clone(),
        actions: actions.clone(),
        deltas: independent_delta.clone(),
    };
    let map::Prepared {
        rows: prepared,
        usage,
        ..
    } = map::prepare(&store, std::slice::from_ref(&update), original.limits, 0).unwrap();
    assert_eq!(prepared.get(&key).unwrap().regrets, independent_delta);
    assert_eq!(usage.rows, 1);
    // Duplicate contributions are reduced in traversal order.
    let double = map::prepare(
        &store,
        &[update.clone(), update.clone()],
        original.limits,
        0,
    )
    .unwrap()
    .rows;
    assert_eq!(
        double[&key].regrets,
        independent_delta
            .iter()
            .map(|v| v * 2.0)
            .collect::<Vec<_>>()
    );
    let mut invalid = update.clone();
    invalid.deltas[0] = f64::NAN;
    assert!(map::prepare(&prepared, &[update.clone(), invalid], original.limits, 0).is_err());
    let mut wrong = update.clone();
    wrong.actions.swap(0, 1);
    assert!(map::prepare(&prepared, &[update, wrong], original.limits, 0).is_err());
    // Public in-memory fields are revalidated before the traversal boundary.
    // Malformed state must not be extended even if card/rule inputs are valid.
    let mut malformed = original.clone();
    malformed.seat_passes[0] = 1;
    assert!(matches!(
        malformed.run_pass(&rules, model(), &mut cache, false),
        Err(rinnegan_trainer::TrainError::Invalid("seat pass counters"))
    ));
    assert_eq!(malformed.next_pass, 0);
    assert_eq!(malformed.seat_passes, [1, 0, 0, 0, 0, 0]);
    assert!(malformed.rows.is_empty());
    assert_eq!(malformed.counters, original.counters);
    malformed.seat_passes = [0; 6];
    malformed.identity.menu = [0; 32];
    assert!(matches!(
        malformed.run_pass(&rules, model(), &mut cache, false),
        Err(rinnegan_trainer::TrainError::Invalid(
            "run identity or schedule"
        ))
    ));
    assert_eq!(malformed.next_pass, 0);
    assert!(malformed.rows.is_empty());
    assert_eq!(malformed.counters, original.counters);
    // Explicit traversal ceilings report the exact requested and available
    // quantities while leaving the committed boundary unchanged.
    let mut bounded = original.clone();
    bounded.limits.scratch_bytes = 1;
    let required = (bounded.limits.max_path * (4096 + bounded.limits.max_path * 64)) as u64;
    let digest = logical_digest(&bounded).unwrap();
    assert!(matches!(
        bounded.run_pass(&rules, model(), &mut cache, false),
        Err(rinnegan_trainer::TrainError::ResourceCapacity {
            component: "scratch bytes", required: bytes, available: 1,
        }) if bytes == required
    ));
    assert_eq!(logical_digest(&bounded).unwrap(), digest);
    bounded.limits = original.limits;
    bounded.limits.max_nodes = 1;
    let digest = logical_digest(&bounded).unwrap();
    assert!(matches!(
        bounded.run_pass(&rules, model(), &mut cache, false),
        Err(rinnegan_trainer::TrainError::ResourceCapacity {
            component: "node count",
            required: 2,
            available: 1,
        })
    ));
    assert_eq!(logical_digest(&bounded).unwrap(), digest);
    bounded.limits = original.limits;
    bounded.limits.max_path = 1;
    let digest = logical_digest(&bounded).unwrap();
    assert!(matches!(
        bounded.run_pass(&rules, model(), &mut cache, false),
        Err(rinnegan_trainer::TrainError::ResourceCapacity {
            component: "path depth",
            required: 2,
            available: 1,
        })
    ));
    assert_eq!(logical_digest(&bounded).unwrap(), digest);
    let mut limited = original.clone();
    limited.limits.max_slots = 1;
    let before = logical_digest(&limited).unwrap();
    assert!(
        limited
            .run_pass(&rules, model(), &mut cache, false)
            .is_err()
    );
    assert_eq!(logical_digest(&limited).unwrap(), before);
    limited.limits = original.limits;
    let retried = limited
        .run_pass(&rules, model(), &mut cache, false)
        .unwrap();
    let mut clean = original;
    let expected = clean.run_pass(&rules, model(), &mut cache, true).unwrap();
    let mut verified_targets = 0;
    for event in &expected.trace {
        if let rinnegan_trainer::serial::TraceEvent::Target {
            key,
            policy,
            action_values,
            delta,
            ..
        } = event
        {
            let mean = policy
                .iter()
                .zip(action_values)
                .fold(0.0, |sum, (p, q)| sum + p * q);
            let independent = action_values.iter().map(|q| q - mean).collect::<Vec<_>>();
            assert_eq!(&independent, delta);
            assert_eq!(clean.rows[key].regrets, independent);
            verified_targets += 1;
        }
    }
    assert!(verified_targets > 0);
    let mut forged = clean.clone();
    let empty_street = forged
        .counters
        .streets
        .iter_mut()
        .find(|c| c.target_visits == 0)
        .unwrap();
    empty_street.action_slots = 1;
    assert!(matches!(
        forged.validate_run(),
        Err(rinnegan_trainer::TrainError::Invalid(
            "inconsistent decision counters"
        ))
    ));
    forged = clean.clone();
    forged.counters.streets[0].forced = forged.limits.max_nodes + 1;
    assert!(matches!(
        forged.validate_run(),
        Err(rinnegan_trainer::TrainError::Invalid(
            "inconsistent traversal node counters"
        ))
    ));
    forged = clean.clone();
    forged.counters.terminals += 1;
    assert!(matches!(
        forged.validate_run(),
        Err(rinnegan_trainer::TrainError::Invalid(
            "inconsistent terminal counters"
        ))
    ));
    assert_eq!(retried.trace_digest, expected.trace_digest);
    assert_eq!(
        logical_digest(&limited).unwrap(),
        logical_digest(&clean).unwrap()
    );
    println!(
        "PHASE12_READ_MISS={}",
        json!({"key":key,"policy":policy,"independent_delta":independent_delta,"committed_rows":usage.rows,"capacity_atomic":true,"in_memory_validation":true,"counter_validation":true,"nonfinite_atomic":true,"action_order_atomic":true,"retry_digest":retried.trace_digest,"verified_targets":verified_targets})
    );
}

#[test]
fn replay_pass() {
    let rules = adapter::reference_rules().unwrap();
    let mut first = run(RunLimits::default());
    let mut second = first.clone();
    let mut global = AssignmentCache::new(first.limits.cache_bytes).unwrap();
    let mut local = AssignmentCache::new(0).unwrap();
    let mut traces = Vec::new();
    for _ in 0..6 {
        let a = first.run_pass(&rules, model(), &mut global, true).unwrap();
        let b = second.run_pass(&rules, model(), &mut local, true).unwrap();
        assert_eq!(a.trace_digest, b.trace_digest);
        assert_eq!(first.rows, second.rows);
        assert_eq!(
            logical_digest(&first).unwrap(),
            logical_digest(&second).unwrap()
        );
        traces.push(a.trace_digest);
    }
    // A hidden opponent/river swap on a legal flop changes no decision key.
    let base = first.next_deal();
    let mut holes: [[u8; 2]; 6] = std::array::from_fn(|i| {
        base.hole_cards(rinnegan_cards::SeatIndex::try_from(i as u8).unwrap())
            .map(u8::from)
    });
    let mut board = base.board().map(u8::from);
    let mut keys: Vec<DecisionKey> = Vec::new();
    for swapped in [false, true] {
        if swapped {
            std::mem::swap(&mut holes[Seat::Btn.index()][1], &mut board[4]);
        }
        let context = HandContext::new(
            "hidden-swap",
            rinnegan_cards::Deal::from_ids(holes, board).unwrap(),
        )
        .unwrap();
        let mut state = PublicState::with_context(&rules, &context).unwrap();
        let mut path = Vec::new();
        // Preflop limp every seat then BB checks. Flop actor SB.
        for _ in 0..6 {
            let actor = state.snapshot().phase.actor().unwrap();
            let action = if actor == Seat::Bb {
                Action::Check
            } else {
                Action::Call
            };
            let menu = MenuId::SmallV1.generate(&state, actor).unwrap();
            let ordinal = menu.actions().iter().position(|a| *a == action).unwrap();
            path.push(rinnegan_trainer::PathEdge::ActionOrdinal(ordinal as u8));
            state = rinnegan_game::apply(&state, actor, action).unwrap();
        }
        state = rinnegan_game::reveal_next(&state, &context).unwrap();
        path.push(rinnegan_trainer::PathEdge::Street(
            rinnegan_game::Street::Flop,
        ));
        let key =
            adapter::decision_key(&state, &context, Seat::Sb, &path, model(), &mut global).unwrap();
        keys.push(key);
    }
    assert_eq!(keys[0], keys[1]);
    let context = HandContext::new("distinct-paths", base).unwrap();
    let mut states = Vec::new();
    let mut distinct = BTreeMap::new();
    for check_first in [false, true] {
        let mut state = PublicState::with_context(&rules, &context).unwrap();
        let mut path = Vec::new();
        let take = |state: &mut PublicState,
                    path: &mut Vec<rinnegan_trainer::PathEdge>,
                    action: Action| {
            let actor = state.snapshot().phase.actor().unwrap();
            let menu = MenuId::SmallV1.generate(state, actor).unwrap();
            let ordinal = menu.actions().iter().position(|a| *a == action).unwrap();
            path.push(rinnegan_trainer::PathEdge::ActionOrdinal(ordinal as u8));
            *state = rinnegan_game::apply(state, actor, action).unwrap();
        };
        for _ in 0..6 {
            let actor = state.snapshot().phase.actor().unwrap();
            let action = match actor {
                Seat::Sb => Action::Call,
                Seat::Bb => Action::Check,
                _ => Action::Fold,
            };
            take(&mut state, &mut path, action);
        }
        state = rinnegan_game::reveal_next(&state, &context).unwrap();
        path.push(rinnegan_trainer::PathEdge::Street(
            rinnegan_game::Street::Flop,
        ));
        if check_first {
            take(&mut state, &mut path, Action::Check);
        }
        let actor = state.snapshot().phase.actor().unwrap();
        let menu = MenuId::SmallV1.generate(&state, actor).unwrap();
        let bet = *menu
            .actions()
            .iter()
            .find(|action| matches!(action, Action::RaiseTo(_)))
            .unwrap();
        take(&mut state, &mut path, bet);
        take(&mut state, &mut path, Action::Call);
        state = rinnegan_game::reveal_next(&state, &context).unwrap();
        path.push(rinnegan_trainer::PathEdge::Street(
            rinnegan_game::Street::Turn,
        ));
        let key =
            adapter::decision_key(&state, &context, Seat::Sb, &path, model(), &mut global).unwrap();
        let actions = MenuId::SmallV1
            .generate(&state, Seat::Sb)
            .unwrap()
            .actions()
            .to_vec();
        adapter::validate_key_and_actions(&key, &actions, &rules).unwrap();
        let row = Row {
            regrets: vec![0.0; actions.len()],
            actions,
        };
        distinct.insert(key, row);
        states.push(state);
    }
    assert_eq!(states[0].snapshot().stacks, states[1].snapshot().stacks);
    assert_eq!(states[0].snapshot().pot, states[1].snapshot().pot);
    assert_eq!(distinct.len(), 2);
    assert_eq!(
        distinct.first_key_value().unwrap().0.bucket,
        distinct.last_key_value().unwrap().0.bucket
    );
    println!(
        "PHASE12_REPLAY_PASS={}",
        json!({"trace_digests":traces,"digest":logical_digest(&first).unwrap(),"hidden_swap_key":keys[0],"distinct_paths":distinct.len()})
    );
}
