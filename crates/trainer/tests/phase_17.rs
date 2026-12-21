use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
    cache::AssignmentCache,
};
use rinnegan_game::ValidatedRules;
use rinnegan_store::ResidentLimits;
use rinnegan_trainer::{
    RunIdentity, RunLimits, SerialRun,
    adapter::reference_rules,
    epoch::{Delivery, EPOCH_PASSES, EpochExecutor, EpochOptions, WorkerVariant},
    resident::ResidentRun,
};
use serde_json::json;
use std::sync::OnceLock;

fn fixture() -> (
    &'static ValidatedRules,
    &'static VerifiedArtifact,
    RunIdentity,
    RunLimits,
) {
    static MODEL: OnceLock<(ValidatedRules, VerifiedArtifact)> = OnceLock::new();
    let (rules, model) = MODEL.get_or_init(|| {
        let directory = tempfile::tempdir().unwrap();
        let model = build_artifact(
            &directory.path().join("cards/manifest.json"),
            ArtifactSpec {
                seed: 17,
                buckets: [4; 3],
                training_count: 128,
                held_out_count: 32,
                card_budget_bytes: 32 << 20,
            },
        )
        .unwrap();
        (reference_rules().unwrap(), model)
    });
    let identity = RunIdentity {
        experiment: *blake3::hash(rinnegan_trainer::epoch::R1_CONTRACT.as_bytes()).as_bytes(),
        rules: *rules.fingerprint().as_bytes(),
        menu: *MenuId::SmallV1.digest().as_bytes(),
        artifact: model.identity(),
        seed: 17,
        stop_after_passes: 288,
    };
    (rules, model, identity, RunLimits::default())
}

fn compare(reference: &SerialRun, resident: &ResidentRun) {
    let expanded = resident.expand_reference().unwrap();
    assert_eq!(expanded.next_pass, reference.next_pass);
    assert_eq!(expanded.seat_passes, reference.seat_passes);
    assert_eq!(expanded.counters, reference.counters);
    assert_eq!(
        resident.next_deal().canonical_bytes(),
        reference.next_deal().canonical_bytes()
    );
    assert_eq!(
        opponent_words(resident.identity().seed, resident.next_pass()),
        opponent_words(reference.identity.seed, reference.next_pass)
    );
    assert_eq!(expanded.rows.len(), reference.rows.len());
    for ((a, expected), (b, actual)) in reference.rows.iter().zip(&expanded.rows) {
        assert_eq!(a, b);
        assert_eq!(expected.actions, actual.actions);
        assert_eq!(
            expected
                .regrets
                .iter()
                .map(|r| r.to_bits())
                .collect::<Vec<_>>(),
            actual
                .regrets
                .iter()
                .map(|r| r.to_bits())
                .collect::<Vec<_>>()
        );
    }
}

fn opponent_words(seed: u64, pass: u64) -> [u64; 8] {
    let mut stream =
        rinnegan_cards::Stream::new(seed, pass, rinnegan_cards::StreamDomain::Opponent);
    std::array::from_fn(|_| stream.next_u64())
}

#[test]
fn chunk_order() {
    let (rules, model, identity, limits) = fixture();
    let mut oracle = SerialRun::new(identity, limits).unwrap();
    let mut cache = AssignmentCache::new(limits.cache_bytes).unwrap();
    let mut traces = Vec::new();
    let mut expected = Vec::new();
    for _ in 0..3 {
        traces.push(
            oracle
                .run_frozen_epoch_reference(rules, model, &mut cache)
                .unwrap(),
        );
        expected.push(oracle.clone());
    }
    let mut digests = Vec::new();
    let mut overlapped = false;
    for workers in [1, 8, 16, 32] {
        for delivery in [Delivery::Ordered, Delivery::Reversed, Delivery::Delayed] {
            let mut run =
                ResidentRun::new_r1(identity, limits, ResidentLimits::micro_r1()).unwrap();
            let mut current = Vec::new();
            for index in 0..3 {
                let report = run
                    .run_epoch_with_options(
                        rules,
                        model,
                        workers,
                        EpochOptions {
                            delivery,
                            ..EpochOptions::default()
                        },
                    )
                    .unwrap();
                assert_eq!(report.active_workers, workers.min(16));
                assert!(report.peak_active_workers <= report.active_workers);
                overlapped |= report.peak_active_workers > 1;
                let ordered: Vec<_> = (0..16).collect();
                let reversed: Vec<_> = (0..16).rev().collect();
                match delivery {
                    Delivery::Ordered => assert_eq!(report.delivery_order, ordered),
                    Delivery::Reversed => {
                        assert_eq!(report.delivery_order, reversed);
                        if workers == 1 {
                            assert_eq!(report.completion_order, reversed);
                        }
                    }
                    Delivery::Delayed => assert_eq!(report.delivery_order, report.completion_order),
                }
                assert!((1..=2).contains(&report.max_queue_depth));
                assert_eq!(report.trace_digests, traces[index]);
                compare(&expected[index], &run);
                current.push(run.logical_digest().unwrap());
                eprintln!(
                    "PHASE17_DIAGNOSTICS={}",
                    json!({"configured_workers":workers,"delivery":format!("{delivery:?}"),
                        "first_pass":report.first_pass,"active_workers":report.active_workers,
                        "peak_active_workers":report.peak_active_workers,
                        "max_queue_depth":report.max_queue_depth,"peak_scratch_bytes":report.peak_scratch_bytes,
                        "merge_bytes":report.merge_bytes,"card_bytes":report.card_bytes,
                        "completion_order":report.completion_order,"delivery_order":report.delivery_order,
                        "reduction_micros":report.reduction_micros})
                );
            }
            if digests.is_empty() {
                digests = current;
            } else {
                assert_eq!(current, digests);
            }
        }
    }
    assert!(overlapped, "no overlapping traversals observed");
    println!(
        "PHASE17_CHUNK_ORDER={}",
        json!({"workers":[1,8,16,32], "orders":["ordered","reversed","delayed"],"digests":digests,"next_pass":288, "seat_passes":vec![48;6],
            "next_deal":oracle.next_deal().canonical_bytes().to_vec(),
            "next_opponent_words":opponent_words(identity.seed, 288)})
    );
}

#[test]
fn worker_abort() {
    let (rules, model, identity, limits) = fixture();
    let resident_limits = ResidentLimits::micro_r1();
    let mut run = ResidentRun::new_r1(identity, limits, resident_limits).unwrap();
    let mut control = ResidentRun::new_r1(identity, limits, resident_limits).unwrap();
    for target in [&mut run, &mut control] {
        target.run_epoch(rules, model, 1).unwrap();
    }
    let digest = run.logical_digest().unwrap();
    let before = run.checkpoint_metadata().unwrap();
    let metrics = serde_json::to_value(run.metrics()).unwrap();
    for options in [
        EpochOptions {
            fail_chunk: Some(15),
            ..EpochOptions::default()
        },
        EpochOptions {
            panic_chunk: Some(15),
            ..EpochOptions::default()
        },
        EpochOptions {
            stale_chunk: Some(15),
            ..EpochOptions::default()
        },
    ] {
        assert!(
            run.run_epoch_with_options(rules, model, 1, options)
                .is_err()
        );
        assert_eq!(run.logical_digest().unwrap(), digest);
        assert_eq!(run.checkpoint_metadata().unwrap(), before);
        assert_eq!(serde_json::to_value(run.metrics()).unwrap(), metrics);
    }
    assert!(
        run.run_epoch_with_options(
            rules,
            model,
            16,
            EpochOptions {
                fail_chunk: Some(0),
                ..EpochOptions::default()
            }
        )
        .is_err()
    );
    assert_eq!(run.logical_digest().unwrap(), digest);
    assert_eq!(run.checkpoint_metadata().unwrap(), before);
    assert_eq!(serde_json::to_value(run.metrics()).unwrap(), metrics);
    run.run_epoch(rules, model, 16).unwrap();
    control.run_epoch(rules, model, 1).unwrap();
    assert_eq!(
        run.logical_digest().unwrap(),
        control.logical_digest().unwrap()
    );
    assert_eq!(
        run.checkpoint_metadata().unwrap(),
        control.checkpoint_metadata().unwrap()
    );

    let retry_digest = run.logical_digest().unwrap();
    run.run_epoch(rules, model, 16).unwrap();
    control.run_epoch(rules, model, 1).unwrap();
    assert_eq!(
        run.logical_digest().unwrap(),
        control.logical_digest().unwrap()
    );

    let mut tight = resident_limits;
    tight.payload_slots = 1;
    let mut refused = ResidentRun::new_r1(identity, limits, tight).unwrap();
    let empty = refused.logical_digest().unwrap();
    assert!(refused.run_epoch(rules, model, 16).is_err());
    assert_eq!(refused.logical_digest().unwrap(), empty);
    assert_eq!(refused.next_pass(), 0);
    println!(
        "PHASE17_WORKER_ABORT={}",
        json!({"prior_digest":digest,"retry_digest":retry_digest,"final_digest":run.logical_digest().unwrap(),"capacity_refused":true,"next_pass":288})
    );
}

#[test]
fn pool_epoch_isolation() {
    let (rules, model, identity, limits) = fixture();
    let resident_limits = ResidentLimits::micro_r1();
    let mut baseline = ResidentRun::new_r1(identity, limits, resident_limits).unwrap();
    let mut expected = Vec::new();
    for _ in 0..3 {
        let report = baseline.run_epoch(rules, model, 1).unwrap();
        expected.push((report.trace_digests, baseline.expand_reference().unwrap()));
    }
    for variant in [WorkerVariant::W1, WorkerVariant::W2, WorkerVariant::W3] {
        for workers in [1, 8, 16] {
            let mut run = ResidentRun::new_r1(identity, limits, resident_limits).unwrap();
            let budget = 32 << 10;
            let mut executor = EpochExecutor::new(variant, workers, Some(budget)).unwrap();
            let first = run
                .run_epoch_with_executor(rules, model, workers, &mut executor)
                .unwrap();
            assert_eq!(first.worker_startups, workers);
            assert_eq!(first.cache_allocations, workers);
            assert_eq!(first.trace_digests, expected[0].0);
            compare(&expected[0].1, &run);
            assert_eq!(
                executor.retained_stack_bytes(),
                workers * rinnegan_trainer::epoch::STACK_BYTES
            );
            assert!(executor.retained_cache_bytes() <= budget);

            let second = run
                .run_epoch_with_executor_options(
                    rules,
                    model,
                    workers,
                    &mut executor,
                    EpochOptions {
                        delivery: Delivery::Reversed,
                        ..EpochOptions::default()
                    },
                )
                .unwrap();
            assert_eq!(second.worker_startups, 0);
            assert_eq!(
                second.cache_allocations,
                if variant == WorkerVariant::W1 {
                    workers
                } else {
                    0
                }
            );
            assert_eq!(second.trace_digests, expected[1].0);
            assert_eq!(second.delivery_order, (0..16).rev().collect::<Vec<_>>());
            assert!((1..=2).contains(&second.max_queue_depth));
            compare(&expected[1].1, &run);

            let digest = run.logical_digest().unwrap();
            let metadata = run.checkpoint_metadata().unwrap();
            for options in [
                EpochOptions {
                    fail_chunk: Some(15),
                    ..EpochOptions::default()
                },
                EpochOptions {
                    stale_chunk: Some(15),
                    ..EpochOptions::default()
                },
                EpochOptions {
                    panic_chunk: Some(15),
                    ..EpochOptions::default()
                },
            ] {
                assert!(
                    run.run_epoch_with_executor_options(
                        rules,
                        model,
                        workers,
                        &mut executor,
                        options,
                    )
                    .is_err()
                );
                assert_eq!(run.logical_digest().unwrap(), digest);
                assert_eq!(run.checkpoint_metadata().unwrap(), metadata);
            }
            assert_eq!(executor.retained_stack_bytes(), 0);
            assert_eq!(executor.retained_cache_bytes(), 0);
            let retry = run
                .run_epoch_with_executor(rules, model, workers, &mut executor)
                .unwrap();
            assert_eq!(retry.worker_startups, workers);
            assert_eq!(retry.trace_digests, expected[2].0);
            compare(&expected[2].1, &run);
        }
    }
    println!(
        "M11_5_POOL_EPOCH_ISOLATION={}",
        json!({"variants": 3, "workers": [1, 8, 16], "epochs": 3, "faults": 3})
    );
}

#[test]
fn cache_budget_parity() {
    let (rules, model, identity, limits) = fixture();
    let resident_limits = ResidentLimits::micro_r1();
    let mut baseline = ResidentRun::new_r1(identity, limits, resident_limits).unwrap();
    let mut expected = Vec::new();
    for _ in 0..3 {
        let report = baseline.run_epoch(rules, model, 1).unwrap();
        expected.push((report.trace_digests, baseline.expand_reference().unwrap()));
    }
    let one_slot = AssignmentCache::slot_bytes();
    for budget in [0, one_slot, 32 << 10] {
        let mut run = ResidentRun::new_r1(identity, limits, resident_limits).unwrap();
        let mut executor = EpochExecutor::new(WorkerVariant::W3, 1, Some(budget)).unwrap();
        for (traces, reference) in &expected {
            let report = run
                .run_epoch_with_executor(rules, model, 1, &mut executor)
                .unwrap();
            assert_eq!(&report.trace_digests, traces);
            compare(reference, &run);
            if budget == 0 {
                assert_eq!(report.cache_hits + report.deal_cache_hits, 0);
                assert_eq!(executor.retained_cache_bytes(), 0);
            } else if budget == one_slot {
                assert!(report.cache_evictions > 0);
            }
            assert!(executor.retained_cache_bytes() <= budget);
        }
    }
    println!(
        "M11_5_CACHE_BUDGET_PARITY={}",
        json!({"disabled": true, "evicting": true, "retained": true, "epochs": 3})
    );
}

#[test]
fn deal_local_only_zero_table_parity() {
    let (rules, model, identity, limits) = fixture();
    let resident_limits = ResidentLimits::micro_r1();
    let mut legacy = ResidentRun::new_r1(identity, limits, resident_limits).unwrap();
    let mut retained = ResidentRun::new_r1(identity, limits, resident_limits).unwrap();

    let mut uncached = EpochExecutor::new(WorkerVariant::W2, 8, Some(0)).unwrap();
    let mut deal_only = EpochExecutor::new(WorkerVariant::W2, 8, Some(0)).unwrap();
    deal_only.enable_deal_local_only().unwrap();
    assert!(
        EpochExecutor::new(WorkerVariant::W3, 8, Some(0))
            .unwrap()
            .enable_deal_local_only()
            .is_err()
    );
    assert!(
        EpochExecutor::new(WorkerVariant::W2, 8, Some(1024))
            .unwrap()
            .enable_deal_local_only()
            .is_err()
    );
    for _ in 0..2 {
        let control = legacy
            .run_epoch_with_executor(rules, model, 8, &mut uncached)
            .unwrap();
        let experiment = retained
            .run_epoch_with_executor(rules, model, 8, &mut deal_only)
            .unwrap();
        assert_eq!(experiment.trace_digests, control.trace_digests);
        assert_eq!(experiment.counters, control.counters);
        assert_eq!(
            retained.logical_digest().unwrap(),
            legacy.logical_digest().unwrap()
        );
        assert_eq!(control.cache_hits + control.deal_cache_hits, 0);
        assert_eq!(experiment.cache_hits + experiment.cache_evictions, 0);
        assert!(experiment.deal_cache_hits > 0);
        assert_eq!(
            experiment.cache_misses + experiment.deal_cache_hits,
            control.cache_misses
        );
        assert_eq!(uncached.retained_cache_bytes(), 0);
        assert_eq!(deal_only.retained_cache_bytes(), 0);
    }
    assert!(deal_only.enable_deal_local_only().is_err());
}

#[test]
fn epoch_freshness() {
    use rinnegan_cfr::{
        full::{regret_matching, unit_regrets},
        sample::choose_weighted,
    };
    use rinnegan_store::{ActionToken, LogicalKey, LogicalRow, ProbeStats, ResidentStore, Update};
    let (rules, model, identity, limits) = fixture();
    let key = LogicalKey {
        path: vec![],
        actor: 0,
        street: 0,
        bucket: 0,
    };
    let actions = vec![
        ActionToken { tag: 0, total: 0 },
        ActionToken { tag: 2, total: 0 },
    ];
    let initial = LogicalRow {
        key: key.clone(),
        actions: actions.clone(),
        regrets: vec![0.0, 0.0],
    };
    let mut r0 = ResidentStore::import(
        rinnegan_trainer::resident::namespace(identity),
        ResidentLimits::micro_r1(),
        std::slice::from_ref(&initial),
        0,
        0,
    )
    .unwrap();
    let mut r1 = ResidentStore::import(
        rinnegan_trainer::resident::namespace(identity),
        ResidentLimits::micro_r1(),
        &[initial],
        0,
        0,
    )
    .unwrap();
    let frozen = r1.frozen_view();
    let mut probes = ProbeStats::default();
    let first_policy =
        regret_matching(frozen.read(&key, &actions, &mut probes).unwrap().unwrap()).unwrap();
    assert_eq!(first_policy, [0.5, 0.5]);
    let (value, deltas) = unit_regrets(&first_policy, &[2.0, 0.0]).unwrap();
    assert_eq!(value, 1.0);
    assert_eq!(deltas, [1.0, -1.0]);
    let update = Update {
        key: key.clone(),
        actions: actions.clone(),
        deltas,
    };
    let batch = r0.prepare(std::slice::from_ref(&update), 0, 0).unwrap();
    r0.commit(batch).unwrap();
    let r0_later = regret_matching(r0.read(&key, &actions).unwrap().unwrap()).unwrap();
    let r1_later =
        regret_matching(frozen.read(&key, &actions, &mut probes).unwrap().unwrap()).unwrap();
    assert_eq!(r0_later, [1.0, 0.0]);
    assert_eq!(r1_later, [0.5, 0.5]);
    assert_eq!(choose_weighted(&r0_later, 0.75).unwrap(), 0);
    assert_eq!(choose_weighted(&r1_later, 0.75).unwrap(), 1);
    let batch = r1.prepare_epoch(&[update], 0, 0, 96, probes, 0).unwrap();
    r1.commit(batch).unwrap();
    assert_eq!(r1.read(&key, &actions).unwrap().unwrap(), [1.0, -1.0]);
    let mut resident = ResidentRun::new_r1(identity, limits, ResidentLimits::micro_r1()).unwrap();
    let mut frozen = SerialRun::new(identity, limits).unwrap();
    let mut sequential = SerialRun::new(identity, limits).unwrap();
    let mut cache = AssignmentCache::new(limits.cache_bytes).unwrap();
    let frozen_traces = frozen
        .run_frozen_epoch_reference(rules, model, &mut cache)
        .unwrap();
    let mut serial_traces = Vec::new();
    for _ in 0..EPOCH_PASSES {
        serial_traces.push(
            sequential
                .run_pass(rules, model, &mut cache, false)
                .unwrap()
                .trace_digest,
        );
    }
    let report = resident.run_epoch(rules, model, 8).unwrap();
    assert_eq!(report.trace_digests, frozen_traces);
    assert_eq!(serial_traces[0], frozen_traces[0]);
    let first_divergence = serial_traces
        .iter()
        .zip(&frozen_traces)
        .position(|(r0, r1)| r0 != r1)
        .unwrap();
    assert!(first_divergence > 0);
    compare(&frozen, &resident);
    println!(
        "PHASE17_EPOCH_FRESHNESS={}",
        json!({"first_divergence":first_divergence,"r0_trace":serial_traces[first_divergence],"r1_trace":frozen_traces[first_divergence],"r1_digest":resident.logical_digest().unwrap(),"initial_policy":first_policy,
            "r0_later":r0_later,"r1_later":r1_later,"fixed_draw":0.75,"r0_action":0,"r1_action":1})
    );
}
