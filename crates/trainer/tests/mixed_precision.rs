use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
};
use rinnegan_cfr::{
    full::{f32_regret_matching, regret_matching},
    sample::choose_weighted,
};
use rinnegan_game::ValidatedRules;
use rinnegan_store::{
    ActionToken, Edge, LogicalKey, Namespace, ProbeStats, RegretFormat, RegretView, ResidentLimits,
    ResidentStore, Update,
    codec::CodecError,
    publish::{WriterLock, publish},
    restore::recover_with_format,
};
use rinnegan_trainer::{
    RunIdentity, RunLimits,
    adapter::reference_rules,
    drift::{compare_sidecars, export_sidecar},
    epoch::{Delivery, EpochExecutor, EpochOptions, WorkerVariant},
    policy::{export_resident_policy, load_indexed_policy},
    resident::{ResidentRun, namespace_with_buckets},
};

fn synthetic_store(format: RegretFormat) -> ResidentStore {
    ResidentStore::new_with_format(
        Namespace {
            rules: [1; 32],
            menu: [2; 32],
            artifact: [3; 32],
            buckets: [169, 4, 4, 4],
        },
        ResidentLimits::default(),
        format,
    )
    .unwrap()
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

fn bits(store: &ResidentStore, bucket: u16) -> Vec<u32> {
    let row = update(bucket, [0.0; 2]);
    let RegretView::F32(values) = store.read_typed(&row.key, &row.actions).unwrap().unwrap() else {
        panic!("expected f32 row");
    };
    values.iter().map(|value| value.to_bits()).collect()
}

#[test]
fn round_balance_once() {
    let mut store = synthetic_store(RegretFormat::F32);
    // Exact dyadic midpoints at the lower endpoint of the 24-bit interval.
    epoch(
        &mut store,
        &[
            update(0, [16_777_216.0, -16_777_218.0]),
            update(1, [16_777_216.0, 16_777_216.0]),
            update(2, [16_777_216.0, -16_777_216.0]),
        ],
    );
    epoch(
        &mut store,
        &[
            update(0, [1.0, -1.0]),
            update(1, [1.0, 0.0]),
            update(1, [1.0, 1.0]),
            update(2, [-16_777_215.75, 16_777_215.75]),
            update(3, [2.0_f64.powi(-150), -2.0_f64.powi(-150)]),
            update(4, [2.0_f64.powi(-149), -2.0_f64.powi(-149)]),
        ],
    );
    assert_eq!(bits(&store, 0), [0x4b800000, 0xcb800002]);
    assert_eq!(bits(&store, 1), [0x4b800001, 0x4b800000]);
    assert_eq!(bits(&store, 2), [0x3e800000, 0xbe800000]);
    assert_eq!(bits(&store, 3), [0, 0x80000000]);
    assert_eq!(bits(&store, 4), [1, 0x80000001]);
    let stats = store.report().f32_epoch.unwrap();
    assert_eq!(stats[0].underflow_updates, 2);
    assert_eq!(stats[0].subnormal_values, 2);
    epoch(&mut store, &[update(1, [0.0, 1.0])]);
    assert_eq!(bits(&store, 1), [0x4b800001, 0x4b800000]);
    println!(
        "MIXED_PRECISION_ROUND_BALANCE_ONCE={}",
        serde_json::json!({
            "rows": (0..5).map(|bucket| bits(&store, bucket)).collect::<Vec<_>>(),
            "underflow": stats[0].underflow_updates,
            "subnormal": stats[0].subnormal_values,
        })
    );
}

#[test]
fn absorbed_update() {
    let mut store = synthetic_store(RegretFormat::F32);
    epoch(&mut store, &[update(0, [16_777_216.0, -16_777_216.0])]);
    epoch(&mut store, &[update(0, [1.0, -1.0])]);
    assert_eq!(bits(&store, 0), [0x4b800000, 0xcb800000]);
    let stats = store.report().f32_epoch.unwrap();
    assert_eq!(stats[0].absorbed_updates, 2);
    assert_eq!(stats[0].absorbed_delta_mass, 2.0);
    // Immutable 10M failure source bits. Expected binary32 words are frozen
    // external fixtures, not narrowing performed by the implementation.
    epoch(
        &mut store,
        &[update(
            1,
            [
                f64::from_bits(0xc1826fd387b50df4),
                f64::from_bits(0xc17f1ffe9dded87d),
            ],
        )],
    );
    assert_eq!(bits(&store, 1), [0xcc137e9c, 0xcbf8fff5]);
    assert_eq!(f32::from_bits(0xcc137e9c), -38_664_816.0);
    assert_eq!(f32::from_bits(0xcbf8fff5), -32_636_906.0);
    let floating = synthetic_store(RegretFormat::F64);
    assert_eq!(
        2 * store.report().allocated.payload,
        floating.report().allocated.payload
    );
    println!(
        "MIXED_PRECISION_ABSORBED_UPDATE={}",
        serde_json::json!({
            "rounded_bits": bits(&store, 0),
            "archived_bits": bits(&store, 1),
            "absorbed_count": stats[0].absorbed_updates,
            "absorbed_mass_bits": stats[0].absorbed_delta_mass.to_bits(),
            "payload_bytes": [store.report().allocated.payload, floating.report().allocated.payload],
        })
    );
}

#[test]
fn atomic_refusal() {
    let mut store = synthetic_store(RegretFormat::F32);
    let mut control = synthetic_store(RegretFormat::F32);
    let initial = [update(0, [1.0, f64::from(f32::MAX)])];
    for run in [&mut store, &mut control] {
        epoch(run, &initial);
    }
    for failure in [
        f64::from(f32::MAX),
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let before = store.physical_digest();
        let boundary = (store.generation(), store.next_pass(), store.row_count());
        assert!(
            store
                .prepare_epoch(
                    &[update(1, [1.0, 2.0]), update(0, [2.0, failure])],
                    boundary.0,
                    boundary.1,
                    96,
                    ProbeStats::default(),
                    0
                )
                .is_err()
        );
        assert_eq!(store.physical_digest(), before);
        assert_eq!(
            (store.generation(), store.next_pass(), store.row_count()),
            boundary
        );
    }
    let fitting = [update(0, [-0.5, -2.0_f64.powi(104)]), update(1, [1.0, 2.0])];
    epoch(&mut store, &fitting);
    epoch(&mut control, &fitting);
    assert_eq!(store.physical_digest(), control.physical_digest());
    println!(
        "MIXED_PRECISION_ATOMIC_REFUSAL={}",
        serde_json::json!({
            "refusals": 4,
            "generation": store.generation(),
            "next_pass": store.next_pass(),
            "row_count": store.row_count(),
            "fitting_retry_bits": [bits(&store, 0), bits(&store, 1)],
        })
    );
}

fn fixture() -> (&'static ValidatedRules, &'static VerifiedArtifact) {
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

fn identity(rules: &ValidatedRules, model: &VerifiedArtifact, epoch: u64) -> RunIdentity {
    RunIdentity {
        experiment: *blake3::hash(b"mixed-precision-v1-test").as_bytes(),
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

fn new_run(identity: RunIdentity, schedule: u64, format: RegretFormat) -> ResidentRun {
    ResidentRun::new_r1_with_profile_and_format(
        identity,
        RunLimits::default(),
        trainer_limits(),
        schedule,
        [4; 3],
        format,
    )
    .unwrap()
}

fn restore(
    path: &std::path::Path,
    rules: &ValidatedRules,
    identity: RunIdentity,
    format: RegretFormat,
) -> Result<ResidentRun, CodecError> {
    let limits = RunLimits::default();
    let resident = trainer_limits();
    Ok(recover_with_format(
        &path.join("checkpoints"),
        namespace_with_buckets(identity, [4; 3]).unwrap(),
        resident,
        format,
        |manifest| {
            ResidentRun::validate_checkpoint_metadata_with_format(
                &manifest.trainer,
                identity,
                limits,
                format,
            )
            .map_err(|_| CodecError::Invalid("trainer checkpoint metadata"))
        },
        |store, manifest| {
            ResidentRun::from_checkpoint_with_profile(
                store,
                &manifest.trainer,
                identity,
                limits,
                resident,
                rules,
                &manifest.logical_digest,
                [4; 3],
            )
            .map_err(|_| CodecError::Invalid("trainer checkpoint state"))
        },
    )?
    .value)
}

#[test]
fn format_isolation() {
    let (rules, model) = fixture();
    let identity = identity(rules, model, 96);
    let mut run = new_run(identity, 96, RegretFormat::F32);
    run.run_epoch(rules, model, 8).unwrap();
    let root = tempfile::tempdir().unwrap();
    let writer = WriterLock::acquire(root.path()).unwrap();
    let metadata = run.checkpoint_metadata().unwrap();
    let digest = run.logical_digest().unwrap();
    publish(
        &writer,
        run.store(),
        metadata,
        digest.clone(),
        None,
        2,
        1 << 30,
        |_| Ok(16 << 30),
    )
    .unwrap();
    drop(writer);
    drop(run);
    assert_eq!(
        restore(root.path(), rules, identity, RegretFormat::F32)
            .unwrap()
            .logical_digest()
            .unwrap(),
        digest
    );
    assert!(restore(root.path(), rules, identity, RegretFormat::F64).is_err());
    assert!(
        restore(
            root.path(),
            rules,
            identity,
            RegretFormat::I32 { units_per_chip: 16 }
        )
        .is_err()
    );

    let run = restore(root.path(), rules, identity, RegretFormat::F32).unwrap();
    let path = root.path().join("policy");
    let policy = export_resident_policy(&path, &run).unwrap();
    let indexed =
        load_indexed_policy(&path, &identity, &RunLimits::default(), [4; 3], 64 << 20).unwrap();
    assert_eq!(policy.regret_format, Some(RegretFormat::F32));
    assert_eq!(indexed.regret_format(), RegretFormat::F32);
    assert_eq!(indexed.policy_digest(), policy.policy_digest);
    assert_eq!(&std::fs::read(path).unwrap()[..8], b"RNGPOL03");
    println!(
        "MIXED_PRECISION_FORMAT_ISOLATION={}",
        serde_json::json!({
            "logical_digest": digest,
            "policy_digest": policy.policy_digest,
            "format": indexed.regret_format(),
            "wrong_format_rejections": 2,
        })
    );
}

#[test]
fn drift_replay() {
    let mut f32_run = synthetic_store(RegretFormat::F32);
    let mut f64_run = synthetic_store(RegretFormat::F64);
    // Exact quarter-chip sequence, modeled in independent integral quarters.
    // These small values are exactly representable in both formats.
    let mut quarters = 0i64;
    for delta in [17i64, -3, 10, -5, -12, 31] {
        quarters += delta;
        for store in [&mut f32_run, &mut f64_run] {
            epoch(
                store,
                &[update(0, [delta as f64 / 4.0, -(delta as f64) / 4.0])],
            );
        }
        let current = bits(&f32_run, 0);
        assert_eq!(f64::from(f32::from_bits(current[0])) * 4.0, quarters as f64);
        assert_eq!(
            f64::from(f32::from_bits(current[1])) * 4.0,
            -quarters as f64
        );
    }

    let (rules, model) = fixture();
    let identity = identity(rules, model, 96);
    let mut control = new_run(identity, 96, RegretFormat::F64);
    let mut candidate = new_run(identity, 96, RegretFormat::F32);
    for run in [&mut control, &mut candidate] {
        run.run_epoch(rules, model, 8).unwrap();
    }
    let root = tempfile::tempdir().unwrap();
    let reference = root.path().join("reference.rows");
    let compact = root.path().join("compact.rows");
    let a = export_sidecar(&control, &reference, 64 << 20, 1 << 20).unwrap();
    let b = export_sidecar(&candidate, &compact, 64 << 20, 1 << 20).unwrap();
    assert_eq!(a.regret_format, RegretFormat::F64);
    assert_eq!(b.regret_format, RegretFormat::F32);
    assert!(
        std::fs::read(&reference)
            .unwrap()
            .starts_with(b"RINNEGAN-DRIFT-ROWS-V1\0")
    );
    assert!(
        std::fs::read(&compact)
            .unwrap()
            .starts_with(b"RINNEGAN-DRIFT-ROWS-V2\0")
    );
    let first =
        serde_json::to_value(compare_sidecars(&reference, &compact, 64 << 20).unwrap()).unwrap();
    let second =
        serde_json::to_value(compare_sidecars(&reference, &compact, 64 << 20).unwrap()).unwrap();
    assert_eq!(first, second);
    assert!(first["coverage"]["intersection"].as_u64().unwrap() > 0);
    // Recomputed checksum must not make an unknown four-byte tag admissible.
    let mut malformed = std::fs::read(&compact).unwrap();
    let tag_offset = b"RINNEGAN-DRIFT-ROWS-V2\0".len() + 4 * 32 + 6 * 8 + 3 * 2;
    assert_eq!(malformed[tag_offset], 2);
    malformed[tag_offset] = 1;
    let footer = malformed.len() - 32;
    let checksum = blake3::hash(&malformed[..footer]);
    malformed[footer..].copy_from_slice(checksum.as_bytes());
    let wrong = root.path().join("wrong.rows");
    std::fs::write(&wrong, &malformed).unwrap();
    assert!(compare_sidecars(&reference, &wrong, 64 << 20).is_err());
    println!(
        "MIXED_PRECISION_DRIFT_REPLAY={}",
        serde_json::json!({
            "exact_quarters": quarters,
            "reference_checksum": a.checksum,
            "candidate_checksum": b.checksum,
            "coverage": first["coverage"],
            "bad_tag_rejected": true,
        })
    );
}

#[test]
fn restart_parity() {
    let (rules, model) = fixture();
    let identity = identity(rules, model, 96);
    let mut control = new_run(identity, 96, RegretFormat::F32);
    let mut expected = Vec::new();
    for _ in 0..3 {
        control.run_epoch(rules, model, 1).unwrap();
        expected.push((
            control.logical_digest().unwrap(),
            control.counters(),
            control.next_deal().canonical_bytes(),
        ));
    }
    let root = tempfile::tempdir().unwrap();
    let baseline = root.path().join("baseline.policy");
    export_resident_policy(&baseline, &control).unwrap();
    drop(control);
    for workers in [1, 8, 16, 32] {
        let path = root.path().join(format!("run-{workers}"));
        std::fs::create_dir(&path).unwrap();
        let mut run = new_run(identity, 96, RegretFormat::F32);
        let mut parent = None;
        for (index, (digest, counters, next_deal)) in expected.iter().enumerate() {
            let mut executor =
                EpochExecutor::new(WorkerVariant::W2, workers.min(16), None).unwrap();
            let before = run.logical_digest().unwrap();
            assert!(
                run.run_epoch_with_executor_options(
                    rules,
                    model,
                    workers,
                    &mut executor,
                    EpochOptions {
                        fail_chunk: Some(0),
                        ..EpochOptions::default()
                    }
                )
                .is_err()
            );
            assert_eq!(run.logical_digest().unwrap(), before);
            run.run_epoch_with_executor_options(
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
            assert_eq!(&run.logical_digest().unwrap(), digest);
            assert_eq!(&run.counters(), counters);
            assert_eq!(&run.next_deal().canonical_bytes(), next_deal);
            if index < 2 {
                let lock = WriterLock::acquire(&path).unwrap();
                let receipt = publish(
                    &lock,
                    run.store(),
                    run.checkpoint_metadata().unwrap(),
                    run.logical_digest().unwrap(),
                    parent,
                    2,
                    1 << 30,
                    |_| Ok(16 << 30),
                )
                .unwrap();
                parent = Some(receipt.identity);
                drop(run);
                drop(executor);
                drop(lock);
                run = restore(&path, rules, identity, RegretFormat::F32).unwrap();
                assert_eq!(&run.logical_digest().unwrap(), digest);
            }
        }
        let policy = path.join("policy");
        export_resident_policy(&policy, &run).unwrap();
        assert_eq!(
            std::fs::read(policy).unwrap(),
            std::fs::read(&baseline).unwrap()
        );
    }
    println!(
        "MIXED_PRECISION_RESTART_PARITY={}",
        serde_json::json!({
            "boundaries": expected,
            "policy_hash": blake3::hash(&std::fs::read(&baseline).unwrap()).to_hex().to_string(),
            "workers": [1,8,16,32],
        })
    );
}

#[test]
fn scheduler_parity_384() {
    let (rules, model) = fixture();
    let identity = identity(rules, model, 384);
    let mut expected = Vec::new();
    for workers in [1, 8, 16, 32] {
        let mut run = new_run(identity, 384, RegretFormat::F32);
        let mut executor = EpochExecutor::new(WorkerVariant::W2, workers, None).unwrap();
        executor.set_numeric_trace_limit(16 << 20);
        // A tiny diagnostic allowance must refuse without changing the state.
        executor.set_choice_trace_limit(1);
        let before = run.logical_digest().unwrap();
        assert!(
            run.run_epoch_with_executor(rules, model, workers, &mut executor)
                .is_err()
        );
        assert_eq!(before, run.logical_digest().unwrap());
        executor.set_choice_trace_limit(32 << 20);
        for index in 0..2 {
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
            let mut last = None;
            let mut recorded = 0u64;
            for choice in report.choice_trace.iter().flatten() {
                let expected_event = last
                    .filter(|(pass, _)| *pass == choice.pass)
                    .map_or(0, |(_, event)| event + 1);
                assert_eq!(choice.event, expected_event);
                if let Some((pass, _)) = last {
                    assert!(choice.pass >= pass);
                }
                let probabilities: Vec<_> = choice.policy_bits[..choice.actions.len()]
                    .iter()
                    .map(|&bits| f64::from_bits(bits))
                    .collect();
                let draw = choice.unit53.unwrap() as f64 * (1.0 / 9_007_199_254_740_992.0);
                assert_eq!(
                    choose_weighted(&probabilities, draw).unwrap(),
                    choice.selected
                );
                recorded += 1;
                last = Some((choice.pass, choice.event));
            }
            assert_eq!(
                recorded,
                report
                    .counters
                    .streets
                    .iter()
                    .map(|s| s.opponent_reads)
                    .sum::<u64>()
            );
            assert!(recorded > 0);
            let actual = (
                run.logical_digest().unwrap(),
                report.trace_digests,
                serde_json::to_value(report.numeric_trace).unwrap(),
                blake3::hash(&serde_json::to_vec(&report.choice_trace).unwrap())
                    .to_hex()
                    .to_string(),
            );
            if workers == 1 {
                expected.push(actual);
            } else {
                assert_eq!(actual, expected[index]);
            }
        }
    }
    let digests: Vec<_> = expected.iter().map(|(logical, passes, trace, choices)| serde_json::json!({
        "logical_digest": logical,
        "pass_trace_digest": blake3::hash(&serde_json::to_vec(passes).unwrap()).to_hex().to_string(),
        "common_trace_digest": blake3::hash(&serde_json::to_vec(trace).unwrap()).to_hex().to_string(),
        "choice_trace_digest": choices,
    })).collect();
    println!(
        "MIXED_PRECISION_SCHEDULER_PARITY_384={}",
        serde_json::json!({
            "workers": [1,8,16,32],
            "epochs": digests,
        })
    );
}

#[test]
fn f32_sampler_parity() {
    let mut rows = Vec::new();
    for values in [
        [0.0, 1.0, 1.0, -0.0],
        [f32::MAX, f32::MAX, f32::from_bits(1), -0.0],
        [-f32::MAX, 0.0, -f32::from_bits(1), -1.0],
        [0.0, f32::from_bits(1), f32::from_bits(2), -1.0],
    ] {
        let wide = regret_matching(&values.map(f64::from)).unwrap();
        let mixed = f32_regret_matching(&values).unwrap();
        assert_eq!(wide, mixed);
        let mut choices = Vec::new();
        for draw in [
            0.0,
            0.25,
            0.5_f64.next_down(),
            0.5,
            0.75,
            1.0_f64.next_down(),
        ] {
            assert_eq!(
                choose_weighted(&wide, draw).unwrap(),
                choose_weighted(&mixed, draw).unwrap()
            );
            choices.push(choose_weighted(&mixed, draw).unwrap());
        }
        rows.push(serde_json::json!({
            "regret_bits": values.map(f32::to_bits),
            "probability_bits": mixed.iter().map(|p| p.to_bits()).collect::<Vec<_>>(),
            "choices": choices,
        }));
    }
    assert!(f32_regret_matching(&[f32::NAN, 1.0]).is_err());
    assert!(f32_regret_matching(&[f32::INFINITY, 1.0]).is_err());
    println!(
        "MIXED_PRECISION_F32_SAMPLER_PARITY={}",
        serde_json::json!({
            "rows": rows,
            "nonfinite_rejections": 2,
        })
    );
}
