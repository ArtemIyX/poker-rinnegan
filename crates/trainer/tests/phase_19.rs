use rinnegan_store::{
    ActionToken, Edge, LogicalKey, Mixer, Namespace, ProbeStats, RegretFormat, RegretView,
    ResidentLimits, ResidentStore, StoreError, Update,
};

fn store(format: RegretFormat) -> ResidentStore {
    ResidentStore::new_with_format(
        Namespace {
            rules: [1; 32],
            menu: [2; 32],
            artifact: [3; 32],
            buckets: [169, 4, 4, 4],
        },
        ResidentLimits {
            mixer: Mixer::Constant,
            ..ResidentLimits::default()
        },
        format,
    )
    .unwrap()
}

fn integer_store(scale: u32) -> ResidentStore {
    store(RegretFormat::I32 {
        units_per_chip: scale,
    })
}

fn update(bucket: u16, deltas: [f64; 2]) -> Update {
    Update {
        key: LogicalKey {
            path: vec![Edge::Action(1)],
            actor: 3,
            street: 0,
            bucket,
        },
        actions: vec![
            ActionToken { tag: 0, total: 0 },
            ActionToken { tag: 2, total: 0 },
        ],
        deltas: deltas.to_vec(),
    }
}

fn epoch(store: &mut ResidentStore, updates: &[Update]) {
    let batch = store
        .prepare_epoch(
            updates,
            store.generation(),
            store.next_pass(),
            96,
            ProbeStats::default(),
            0,
        )
        .unwrap();
    store.commit(batch).unwrap();
}

fn units(store: &ResidentStore, bucket: u16) -> Vec<i32> {
    let row = update(bucket, [0.0; 2]);
    match store.read_typed(&row.key, &row.actions).unwrap().unwrap() {
        RegretView::I32 { units, .. } => units.to_vec(),
        RegretView::F64(_) => panic!("expected integer row"),
    }
}

#[test]
fn round_once() {
    let mut store = integer_store(1);
    // Per-contribution rounding would erase the first three contributions.
    // The adjacent-pair tree yields (+1.5, -1.5), rounded once to (+2, -2).
    epoch(
        &mut store,
        &[
            update(0, [0.5, -0.5]),
            update(1, [0.25, -0.25]),
            update(0, [0.5, -0.5]),
            update(0, [0.5, -0.5]),
            update(2, [2.5, -2.5]),
        ],
    );
    assert_eq!(units(&store, 0), [2, -2]);
    assert_eq!(units(&store, 1), [0, 0]);
    assert_eq!(units(&store, 2), [2, -2]);
    assert_eq!(store.row_count(), 3);
    epoch(&mut store, &[update(0, [0.5, -0.5])]);
    assert_eq!(units(&store, 0), [2, -2]);
    let mut small = integer_store(1);
    epoch(
        &mut small,
        &[
            update(0, [0.4, -0.4]),
            update(0, [0.4, -0.4]),
            update(1, [0.4, -0.4]),
        ],
    );
    epoch(&mut small, &[update(1, [0.4, -0.4])]);
    assert_eq!(units(&small, 0), [1, -1]);
    assert_eq!(units(&small, 1), [0, 0]);
    assert_eq!(small.row_count(), 2);

    println!(
        "PHASE19_ROUND_ONCE={}",
        serde_json::json!({"units":[units(&store,0),units(&store,1),units(&store,2)], "rows":store.row_count()})
    );
}

#[test]
fn overflow() {
    let mut store = integer_store(1);
    epoch(
        &mut store,
        &[update(1, [f64::from(i32::MAX), f64::from(i32::MIN)])],
    );
    for delta in [
        [1.0, 0.0],
        [0.0, -1.0],
        [f64::NAN, 0.0],
        [0.0, f64::INFINITY],
    ] {
        let before = store.physical_digest();
        let boundary = (store.generation(), store.next_pass(), store.row_count());
        // Constant mixer places both rows in one shard. The lower bucket
        // is prepared first; the second row must refuse the entire write set.
        let result = store.prepare_epoch(
            &[update(0, [10.0, 20.0]), update(1, delta)],
            boundary.0,
            boundary.1,
            96,
            ProbeStats::default(),
            0,
        );
        let Err(StoreError::Integer(context)) = result else {
            panic!("expected structured integer refusal");
        };
        assert_eq!(context.key.bucket, 1);
        assert_eq!(context.units_per_chip, 1);
        assert_eq!(context.attempted_generation, boundary.0 + 1);
        assert_eq!(store.physical_digest(), before);
        assert_eq!(
            (store.generation(), store.next_pass(), store.row_count()),
            boundary
        );
    }
    // Both increments exceed i32, but the final widened sums fit exactly.
    epoch(
        &mut store,
        &[update(1, [-4_294_967_295.0, 4_294_967_295.0])],
    );
    assert_eq!(units(&store, 1), [i32::MIN, i32::MAX]);
    println!(
        "PHASE19_OVERFLOW={}",
        serde_json::json!({"atomic_refusals":4,"widened_cancellation":units(&store,1)})
    );
}

#[test]
fn drift() {
    let mut integer = integer_store(1);
    let mut reference = store(RegretFormat::F64);
    for value in [7.0, -2.0, -12.0, 9.0] {
        let updates = [update(0, [value, -value])];
        epoch(&mut integer, &updates);
        epoch(&mut reference, &updates);
        let row = update(0, [0.0; 2]);
        let RegretView::F64(values) = reference
            .read_typed(&row.key, &row.actions)
            .unwrap()
            .unwrap()
        else {
            panic!("expected floating row");
        };
        assert_eq!(
            units(&integer, 0)
                .iter()
                .copied()
                .map(f64::from)
                .collect::<Vec<_>>(),
            values
        );
    }
    // Exact dyadic oracle: all contributions are eighths of a chip. At
    // scale four a single rounded increment contributes at most one eighth
    // of a chip of error, including ties on either side of zero.
    let mut integer = integer_store(4);
    let mut exact_eighths = 0i64;
    let mut errors = Vec::new();
    for (index, eighths) in [1i64, 3, -1, -3, 5, -7, 9, 2].into_iter().enumerate() {
        exact_eighths += eighths;
        epoch(
            &mut integer,
            &[update(0, [eighths as f64 / 8.0, -(eighths as f64) / 8.0])],
        );
        let actual = units(&integer, 0);
        let error = i64::from(actual[0]) * 2 - exact_eighths;
        assert!(error.abs() <= index as i64 + 1);
        assert_eq!(actual[0], -actual[1]);
        errors.push(error);
    }
    assert_eq!(errors, [-1, 0, 1, 0, -1, -2, -3, -3]);
    println!(
        "PHASE19_DRIFT={}",
        serde_json::json!({"integral_equal":true,"dyadic_errors_eighths":errors})
    );
}

#[test]
fn equal_slot_payload_charge() {
    let integer = integer_store(16);
    let floating = store(RegretFormat::F64);
    assert_eq!(
        integer.report().allocated.payload * 2,
        floating.report().allocated.payload
    );
    println!(
        "PHASE19_EQUAL_SLOT_PAYLOAD_CHARGE={}",
        serde_json::json!({"f64":floating.report().allocated.payload,"i32":integer.report().allocated.payload})
    );
}

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
};
use rinnegan_game::ValidatedRules;
use rinnegan_trainer::{
    RunIdentity, RunLimits,
    adapter::reference_rules,
    epoch::{Delivery, EpochExecutor, EpochOptions, WorkerVariant},
    policy::{export_resident_policy, load_indexed_policy, load_policy},
    resident::ResidentRun,
    simulate::{evaluate_frozen_lineup, evaluate_frozen_lineup_with_visits},
};

fn trainer_fixture() -> (&'static ValidatedRules, &'static VerifiedArtifact) {
    static MODEL: std::sync::OnceLock<(ValidatedRules, VerifiedArtifact)> =
        std::sync::OnceLock::new();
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
    (rules, model)
}

fn trainer_identity(rules: &ValidatedRules, model: &VerifiedArtifact, epoch: u64) -> RunIdentity {
    RunIdentity {
        experiment: *blake3::hash(b"phase19-test-i32-scale16").as_bytes(),
        rules: *rules.fingerprint().as_bytes(),
        menu: *MenuId::SmallV1.digest().as_bytes(),
        artifact: model.identity(),
        seed: 17,
        stop_after_passes: epoch * 3,
    }
}

fn trainer_limits() -> ResidentLimits {
    let mut limits = ResidentLimits::micro_r1();
    limits.ledger.workers = 384 << 20;
    limits.ledger.merge = 128 << 20;
    limits.ledger.cards = 64 << 20;
    limits
}

#[test]
fn integer_scheduler_and_common_trace() {
    let (rules, model) = trainer_fixture();
    let format = RegretFormat::I32 { units_per_chip: 16 };
    let mut reference = Vec::new();
    for workers in [1, 8, 16, 32] {
        let identity = trainer_identity(rules, model, 384);
        let mut run = ResidentRun::new_r1_with_profile_and_format(
            identity,
            RunLimits::default(),
            trainer_limits(),
            384,
            [4; 3],
            format,
        )
        .unwrap();
        let mut executor = EpochExecutor::new(WorkerVariant::W2, workers, None).unwrap();
        executor.set_numeric_trace_limit(16 << 20);
        for epoch in 0..2 {
            let report = run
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
            assert_eq!(report.active_workers, workers);
            assert!(!report.numeric_trace.is_empty());
            let evidence = (
                run.logical_digest().unwrap(),
                report.trace_digests,
                serde_json::to_value(report.numeric_trace).unwrap(),
            );
            if workers == 1 {
                reference.push(evidence);
            } else {
                assert_eq!(evidence, reference[epoch]);
            }
        }
        let metadata = run.checkpoint_metadata().unwrap();
        ResidentRun::validate_checkpoint_metadata_with_format(
            &metadata,
            identity,
            run.limits(),
            format,
        )
        .unwrap();
        assert!(
            ResidentRun::validate_checkpoint_metadata(&metadata, identity, run.limits()).is_err()
        );
        assert!(
            ResidentRun::validate_checkpoint_metadata_with_format(
                &metadata,
                identity,
                run.limits(),
                RegretFormat::I32 { units_per_chip: 4 }
            )
            .is_err()
        );
    }
    println!(
        "PHASE19_INTEGER_SCHEDULER_AND_COMMON_TRACE={}",
        serde_json::json!({"workers":[1,8,16,32],"digests":reference.iter().map(|(digest,_,_)|digest).collect::<Vec<_>>()})
    );
}

#[test]
fn integer_sampler_boundaries() {
    use rinnegan_cfr::{
        full::{integer_regret_matching, regret_matching},
        sample::choose_weighted,
    };
    for values in [
        [0, 1, 1, -3],
        [i32::MAX, i32::MAX, 0, i32::MIN],
        [i32::MIN, 0, -2, -1],
        [1, 1, 1, 1],
    ] {
        let integer = integer_regret_matching(&values).unwrap();
        let floating = regret_matching(&values.map(f64::from)).unwrap();
        assert_eq!(integer, floating);
        for draw in [
            0.0,
            0.25,
            0.5_f64.next_down(),
            0.5,
            0.75,
            1.0_f64.next_down(),
        ] {
            assert_eq!(
                choose_weighted(&integer, draw).unwrap(),
                choose_weighted(&floating, draw).unwrap()
            );
        }
    }
    let probabilities = integer_regret_matching(&[0, 1, 1, 0]).unwrap();
    assert_eq!(choose_weighted(&probabilities, 0.0).unwrap(), 1);
    assert_eq!(choose_weighted(&probabilities, 0.5).unwrap(), 2);
    assert!(integer_regret_matching(&[]).is_err());
    println!(
        "PHASE19_INTEGER_SAMPLER_BOUNDARIES={}",
        serde_json::json!({"exact_boundary_ordinals":[1,2],"matching_equal":true})
    );
}

#[test]
fn indexed_integer_policy_and_frozen_lineup() {
    let (rules, model) = trainer_fixture();
    let identity = trainer_identity(rules, model, 96);
    let limits = RunLimits::default();
    let format = RegretFormat::I32 { units_per_chip: 16 };
    let mut run = ResidentRun::new_r1_with_profile_and_format(
        identity,
        limits,
        trainer_limits(),
        96,
        [4; 3],
        format,
    )
    .unwrap();
    for epoch in 1..=3 {
        let report = run.run_epoch(rules, model, 8).unwrap();
        assert_eq!(report.next_pass, epoch * 96);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("integer.policy");
    let receipt = export_resident_policy(&path, &run).unwrap();
    assert_eq!(receipt.regret_format, Some(format));
    assert!(load_indexed_policy(&path, &identity, &limits, [4; 3], 1).is_err());
    let indexed = load_indexed_policy(&path, &identity, &limits, [4; 3], 64 << 20).unwrap();
    let decoded = load_policy(&path, &identity, &limits).unwrap();
    assert_eq!(indexed.policy_digest(), decoded.policy_digest());
    assert_eq!(indexed.regret_format(), format);
    assert_eq!(decoded.regret_format(), format);
    assert_eq!(indexed.row_count(), decoded.rows().len());
    for (index, row) in decoded.rows().iter().enumerate() {
        assert_eq!(&indexed.row(index).unwrap(), row);
    }
    let mut numeric_index = 0;
    run.stream_numeric_rows(|row| {
        let expected = &decoded.rows()[numeric_index];
        assert_eq!(row.key, &expected.key);
        assert_eq!(row.actions, expected.actions);
        assert_eq!(row.regret_format, format);
        assert!(
            row.raw_regret_bits
                .iter()
                .all(|&bits| bits <= u64::from(u32::MAX))
        );
        assert_eq!(
            row.probability_bits
                .iter()
                .map(|&bits| f64::from_bits(bits) as f32)
                .collect::<Vec<_>>(),
            expected.probabilities
        );
        numeric_index += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(numeric_index, indexed.row_count());
    let mut arm = Vec::new();
    let mut replay = Vec::new();
    for records in [&mut arm, &mut replay] {
        evaluate_frozen_lineup(
            &indexed,
            &indexed,
            rules,
            model,
            812,
            0,
            4,
            limits.cache_bytes,
            |block| {
                records.push(serde_json::to_value(block).unwrap());
                Ok(())
            },
        )
        .unwrap();
    }
    assert_eq!(arm, replay);
    let mut observed = 0u64;
    let mut visited_arm = Vec::new();
    evaluate_frozen_lineup_with_visits(
        &indexed,
        &indexed,
        rules,
        model,
        812,
        0,
        4,
        limits.cache_bytes,
        |block| {
            visited_arm.push(serde_json::to_value(block).unwrap());
            Ok(())
        },
        |visit| {
            assert!(visit.ordinal < visit.lookup.actions.len());
            observed += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(arm, visited_arm);
    assert!(observed > 0);
    assert_eq!(arm.len(), 4);
    for block in &arm {
        assert_eq!(block["focal_utilities"].as_array().unwrap().len(), 6);
    }
    println!(
        "PHASE19_INDEXED_INTEGER_POLICY_AND_FROZEN_LINEUP={}",
        serde_json::json!({"logical_digest":run.logical_digest().unwrap(),"policy_digest":receipt.policy_digest,"blocks":arm,"visits":observed})
    );
}
