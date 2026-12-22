use rinnegan_game::{Action, Phase, PublicState, Seat, Street, apply};
use rinnegan_store::{
    ActionToken, LogicalKey, Namespace, ProbeStats, RegretFormat, RegretView, ResidentLimits,
    ResidentStore, Update,
    publish::{WriterLock, publish},
    restore::recover_with_format,
};
use rinnegan_trainer::{
    adapter::reference_rules,
    pruning::{PruneMode, PruningConfig, PruningEpoch, PruningReason, classify, inspect_successor},
};

const EPOCH: u64 = 96;
const ACTIONS: [ActionToken; 2] = [
    ActionToken { tag: 0, total: 0 },
    ActionToken { tag: 2, total: 0 },
];

fn namespace() -> Namespace {
    Namespace {
        rules: [1; 32],
        menu: [2; 32],
        artifact: [3; 32],
        buckets: [169, 4, 4, 4],
    }
}

fn key(bucket: u16) -> LogicalKey {
    LogicalKey {
        path: vec![],
        actor: 0,
        street: 0,
        bucket,
    }
}

fn update(bucket: u16, deltas: [f64; 2]) -> Update {
    Update {
        key: key(bucket),
        actions: ACTIONS.to_vec(),
        deltas: deltas.to_vec(),
    }
}

fn commit(store: &mut ResidentStore, updates: &[Update]) {
    let batch = store
        .prepare_epoch(
            updates,
            store.generation(),
            store.next_pass(),
            EPOCH,
            ProbeStats::default(),
            0,
        )
        .unwrap();
    store.commit(batch).unwrap();
}

fn materialization(store: &ResidentStore, bucket: u16) -> (Vec<f64>, u32, Vec<f64>) {
    let view = store.read_typed(&key(bucket), &ACTIONS).unwrap().unwrap();
    let RegretView::DiscountedF64 {
        values, last_epoch, ..
    } = view
    else {
        panic!("expected discounted f64 view");
    };
    (values.to_vec(), last_epoch, view.to_vec())
}

#[test]
fn lazy_gap() {
    let limits = ResidentLimits::default();
    let mut store =
        ResidentStore::new_with_format(namespace(), limits, RegretFormat::DiscountedF64).unwrap();
    commit(&mut store, &[]);
    commit(&mut store, &[update(0, [6.0, -6.0])]);
    commit(&mut store, &[]);
    commit(&mut store, &[]);
    let before = store.physical_digest();
    assert_eq!(
        materialization(&store, 0),
        (vec![6.0, -6.0], 2, vec![3.0, -3.0])
    );
    assert_eq!(before, store.physical_digest());

    let directory = tempfile::tempdir().unwrap();
    let writer = WriterLock::acquire(directory.path()).unwrap();
    publish(
        &writer,
        &store,
        serde_json::json!({"fixture":"lazy_gap"}),
        before.clone(),
        None,
        2,
        0,
        |_| Ok(u64::MAX),
    )
    .unwrap();
    drop(writer);
    let restored = recover_with_format(
        &directory.path().join("checkpoints"),
        namespace(),
        limits,
        RegretFormat::DiscountedF64,
        |_| Ok(()),
        |store, _| Ok(store),
    )
    .unwrap();
    let mut restored = restored.value;
    assert_eq!(restored.physical_digest(), before);
    assert_eq!(
        materialization(&restored, 0),
        (vec![6.0, -6.0], 2, vec![3.0, -3.0])
    );

    for candidate in [&mut store, &mut restored] {
        commit(candidate, &[]);
        commit(candidate, &[update(0, [1.0, 0.0])]);
        assert_eq!(
            materialization(candidate, 0),
            (vec![3.0, -2.0], 6, vec![3.0, -2.0])
        );
    }
    assert_eq!(store.physical_digest(), restored.physical_digest());
}

#[test]
fn direct_weighted_sum() {
    let mut store = ResidentStore::new_with_format(
        namespace(),
        ResidentLimits::default(),
        RegretFormat::DiscountedF64,
    )
    .unwrap();
    let rows = [
        Some([4, -5]),
        None,
        Some([-2, 7]),
        Some([0, 0]),
        None,
        Some([2, -3]),
        None,
        Some([-1, 0]),
        Some([10, -9]),
    ];
    let mut exact = [0i64; 2];
    let mut last = 0;
    for (index, deltas) in rows.into_iter().enumerate() {
        let epoch = index + 1;
        if let Some(deltas) = deltas {
            for (sum, delta) in exact.iter_mut().zip(deltas) {
                *sum += epoch as i64 * delta;
            }
            commit(&mut store, &[update(0, deltas.map(|delta| delta as f64))]);
            last = epoch as u32;
        } else {
            commit(&mut store, &[]);
        }
        let (_, stamp, effective) = materialization(&store, 0);
        assert_eq!(stamp, last);
        for (sum, value) in exact.iter().zip(effective) {
            let reference = *sum as f64 / epoch as f64;
            assert!((value - reference).abs() <= 1e-10 * reference.abs().max(1.0));
        }
    }
}

#[test]
fn protected_actions() {
    let threshold = -10.0;
    assert_eq!(
        classify(Street::River, true, false, 0.0, -1e9, threshold),
        PruningReason::River
    );
    assert_eq!(
        classify(Street::Preflop, true, true, 0.5, -1e9, threshold),
        PruningReason::Uniform
    );
    assert_eq!(
        classify(Street::Preflop, false, false, 0.0, -1e9, threshold),
        PruningReason::Unseen
    );
    assert_eq!(
        classify(
            Street::Preflop,
            true,
            false,
            f64::MIN_POSITIVE,
            -1e9,
            threshold
        ),
        PruningReason::PositiveMass
    );
    assert_eq!(
        classify(Street::Preflop, true, false, 0.0, threshold, threshold),
        PruningReason::Threshold
    );
    assert_eq!(
        classify(Street::Preflop, true, false, 0.0, -1e9, threshold),
        PruningReason::Eligible
    );

    let rules = reference_rules().unwrap();
    let mut state = PublicState::new(&rules).unwrap();
    for _ in 0..4 {
        let Phase::Betting { actor } = &state.snapshot().phase else {
            panic!("expected betting");
        };
        state = apply(&state, *actor, Action::Fold).unwrap();
    }
    let Phase::Betting { actor } = &state.snapshot().phase else {
        panic!("expected heads-up betting");
    };
    let successor = apply(&state, *actor, Action::Fold).unwrap();
    assert_eq!(
        inspect_successor(&successor),
        PruningReason::ImmediateTerminal
    );
}

#[test]
fn forced_block() {
    let config = PruningConfig {
        threshold_bits: (-10.0f64).to_bits(),
        warmup_epochs: 96,
        forced_interval_epochs: 16,
    };
    let first = (112 - 1) * EPOCH;
    for pass in first - EPOCH..first + EPOCH {
        let decision = config.decision_with_random(pass, false).unwrap();
        let wanted = if pass < first || pass >= first + 6 {
            PruneMode::Selective
        } else {
            PruneMode::Forced
        };
        assert_eq!(decision.mode, wanted);
    }
    for pass in first..first + 6 {
        assert_eq!(
            config.decision_with_random(pass, true).unwrap().mode,
            PruneMode::Forced
        );
        assert_eq!(
            config
                .decision_with_random(pass + 16 * EPOCH, false)
                .unwrap()
                .mode,
            PruneMode::Forced
        );
    }
    let seats: Vec<_> = (first..first + 6)
        .map(|p| Seat::ORDER[(p % 6) as usize])
        .collect();
    assert_eq!(seats, Seat::ORDER);
    let checkpoint = serde_json::to_vec(&config).unwrap();
    let restored: PruningConfig = serde_json::from_slice(&checkpoint).unwrap();
    for pass in first..first + EPOCH {
        assert_eq!(
            config.decision_with_random(pass, false).unwrap(),
            restored.decision_with_random(pass, false).unwrap()
        );
    }
    let uninterrupted = PruningEpoch::new(config, 17, first, EPOCH).unwrap();
    let resumed = PruningEpoch::new(restored, 17, first, EPOCH).unwrap();
    for pass in first..first + EPOCH {
        assert_eq!(
            uninterrupted.decision(pass).unwrap(),
            resumed.decision(pass).unwrap()
        );
    }
}

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
};
use rinnegan_game::ValidatedRules;
use rinnegan_trainer::{
    RunIdentity, RunLimits,
    epoch::{Delivery, EpochOptions},
    policy::export_resident_policy,
    resident::{ResidentRun, namespace_with_buckets},
    variant::LearningVariant,
};

fn fixture() -> (ValidatedRules, VerifiedArtifact) {
    let dir = tempfile::tempdir().unwrap();
    let model = build_artifact(
        &dir.path().join("cards/manifest.json"),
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
}

fn resident(
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    variant: LearningVariant,
) -> ResidentRun {
    let format = match variant {
        LearningVariant::R2 => RegretFormat::DiscountedF64,
        _ => RegretFormat::F64,
    };
    let identity = RunIdentity {
        experiment: *blake3::hash(&serde_json::to_vec(&variant).unwrap()).as_bytes(),
        rules: *rules.fingerprint().as_bytes(),
        menu: *MenuId::SmallV1.digest().as_bytes(),
        artifact: model.identity(),
        seed: 17,
        stop_after_passes: 288,
    };
    ResidentRun::new_r1_with_profile_format_and_variant(
        identity,
        RunLimits::default(),
        ResidentLimits::micro_r1(),
        EPOCH,
        [4; 3],
        format,
        variant,
    )
    .unwrap()
}

fn restore_resident(run: &ResidentRun, rules: &ValidatedRules) -> ResidentRun {
    let dir = tempfile::tempdir().unwrap();
    let lock = WriterLock::acquire(dir.path()).unwrap();
    let meta = run.checkpoint_metadata().unwrap();
    let identity = run.identity();
    let format = run.regret_format();
    let limits = run.limits();
    let resident_limits = run.store().limits();
    let variant = run.learning_variant();
    publish(
        &lock,
        run.store(),
        meta.clone(),
        run.logical_digest().unwrap(),
        None,
        2,
        0,
        |_| Ok(u64::MAX),
    )
    .unwrap();
    drop(lock);
    assert!(
        ResidentRun::validate_checkpoint_metadata_with_variant(
            &meta,
            identity,
            limits,
            format,
            LearningVariant::R1
        )
        .is_err()
    );
    recover_with_format(
        &dir.path().join("checkpoints"),
        namespace_with_buckets(identity, [4; 3]).unwrap(),
        resident_limits,
        format,
        |manifest| {
            ResidentRun::validate_checkpoint_metadata_with_variant(
                &manifest.trainer,
                identity,
                limits,
                format,
                variant,
            )
            .unwrap();
            Ok(())
        },
        |store, manifest| {
            Ok(ResidentRun::from_checkpoint_with_profile(
                store,
                &manifest.trainer,
                identity,
                limits,
                resident_limits,
                rules,
                &manifest.logical_digest,
                [4; 3],
            )
            .unwrap())
        },
    )
    .unwrap()
    .value
}

#[test]
fn variant_resume() {
    let (rules, model) = fixture();
    let variants = [
        LearningVariant::R2,
        LearningVariant::R3(PruningConfig {
            threshold_bits: (-0.5f64).to_bits(),
            warmup_epochs: 1,
            forced_interval_epochs: 2,
        }),
    ];
    for variant in variants {
        let mut reference = resident(&rules, &model, variant);
        let mut candidate = resident(&rules, &model, variant);
        for boundary in [96, 192, 288] {
            reference.run_epoch(&rules, &model, 16).unwrap();
            let before = candidate.logical_digest().unwrap();
            let counters = candidate.counters();
            assert!(
                candidate
                    .run_epoch_with_options(
                        &rules,
                        &model,
                        4,
                        EpochOptions {
                            fail_chunk: Some(0),
                            ..EpochOptions::default()
                        }
                    )
                    .is_err()
            );
            assert_eq!(candidate.logical_digest().unwrap(), before);
            assert_eq!(candidate.counters(), counters);
            candidate
                .run_epoch_with_options(
                    &rules,
                    &model,
                    4,
                    EpochOptions {
                        delivery: Delivery::Reversed,
                        ..EpochOptions::default()
                    },
                )
                .unwrap();
            assert_eq!(candidate.next_pass(), boundary);
            assert_eq!(
                candidate.logical_digest().unwrap(),
                reference.logical_digest().unwrap()
            );
            assert_eq!(candidate.counters(), reference.counters());
            if boundary < 288 {
                candidate = restore_resident(&candidate, &rules);
                assert_eq!(
                    candidate.logical_digest().unwrap(),
                    reference.logical_digest().unwrap()
                );
            }
        }
        if matches!(variant, LearningVariant::R3(_)) {
            let counts = candidate.counters();
            assert_eq!(counts.pruning_passes.forced, [1; 6]);
            assert!(
                counts
                    .streets
                    .iter()
                    .map(|s| s.pruning.skipped)
                    .sum::<u64>()
                    > 0
            );
        }
        candidate = restore_resident(&candidate, &rules);
        assert_eq!(
            candidate.logical_digest().unwrap(),
            reference.logical_digest().unwrap()
        );
        assert_eq!(candidate.counters(), reference.counters());
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("reference.bin");
        let b = dir.path().join("resumed.bin");
        export_resident_policy(&a, &reference).unwrap();
        export_resident_policy(&b, &candidate).unwrap();
        assert_eq!(std::fs::read(a).unwrap(), std::fs::read(b).unwrap());
    }
}

#[test]
fn no_op_pruning_parity() {
    let (rules, model) = fixture();
    let mut reference = resident(&rules, &model, LearningVariant::R1);
    let mut forced_full = resident(
        &rules,
        &model,
        LearningVariant::R3(PruningConfig {
            threshold_bits: (-0.5f64).to_bits(),
            warmup_epochs: 3,
            forced_interval_epochs: 2,
        }),
    );
    let mut no_eligible = resident(
        &rules,
        &model,
        LearningVariant::R3(PruningConfig {
            threshold_bits: (-f64::MAX).to_bits(),
            warmup_epochs: 0,
            forced_interval_epochs: 2,
        }),
    );
    for _ in 0..3 {
        reference.run_epoch(&rules, &model, 4).unwrap();
        forced_full.run_epoch(&rules, &model, 4).unwrap();
        no_eligible.run_epoch(&rules, &model, 4).unwrap();
        let expected = reference.semantic_digest().unwrap();
        assert_eq!(forced_full.semantic_digest().unwrap(), expected);
        assert_eq!(no_eligible.semantic_digest().unwrap(), expected);
        assert_eq!(
            forced_full.next_deal().canonical_bytes(),
            reference.next_deal().canonical_bytes()
        );
        assert_eq!(
            no_eligible
                .counters()
                .streets
                .iter()
                .map(|s| s.pruning.skipped)
                .sum::<u64>(),
            0
        );
    }
}
