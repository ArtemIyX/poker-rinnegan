use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, build_artifact},
    cache::AssignmentCache,
};
use rinnegan_store::{
    ResidentStore,
    capacity::ResidentLimits,
    codec::CodecError,
    publish::{WriterLock, publish},
    restore::recover,
};
use rinnegan_trainer::{
    RunIdentity, RunLimits, SerialRun, TrainError,
    adapter::reference_rules,
    digest::logical_digest,
    policy::{export_policy, export_resident_policy, load_policy},
    resident::{ResidentRun, namespace},
    simulate::play,
};

#[test]
fn resident_recovery() {
    let directory = tempfile::tempdir().unwrap();
    let rules = reference_rules().unwrap();
    let model = build_artifact(
        &directory.path().join("cards/manifest.json"),
        ArtifactSpec {
            seed: 17,
            buckets: [4; 3],
            training_count: 128,
            held_out_count: 32,
            card_budget_bytes: 8 << 20,
        },
    )
    .unwrap();
    let identity = RunIdentity {
        experiment: *blake3::Hash::from_hex(
            "08cb4415b5401985c2c80d0ac8363811bf8845d279ef1b25a00fe8b5ddf565c7",
        )
        .unwrap()
        .as_bytes(),
        rules: *rules.fingerprint().as_bytes(),
        menu: *MenuId::SmallV1.digest().as_bytes(),
        artifact: model.identity(),
        seed: 17,
        stop_after_passes: 120,
    };
    let limits = RunLimits::default();
    let resident_limits = ResidentLimits::default();
    let run_path = directory.path().join("run");
    std::fs::create_dir(&run_path).unwrap();
    let checkpoints = run_path.join("checkpoints");
    let mut reference = SerialRun::new(identity, limits).unwrap();
    let mut resident = ResidentRun::new(identity, limits, resident_limits).unwrap();
    let mut ref_cache = AssignmentCache::new(limits.cache_bytes).unwrap();
    let mut resident_cache = AssignmentCache::new(limits.cache_bytes).unwrap();
    let mut parent = None;
    let mut writer = WriterLock::acquire(&run_path).unwrap();

    for pass in 1..=120 {
        let expected = reference
            .run_pass(&rules, &model, &mut ref_cache, true)
            .unwrap();
        let actual = resident
            .run_pass(&rules, &model, &mut resident_cache, true)
            .unwrap();
        assert_eq!(expected.pass, actual.pass);
        assert_eq!(expected.utility.to_bits(), actual.utility.to_bits());
        assert_eq!(expected.trace_digest, actual.trace_digest);
        assert_eq!(
            serde_json::to_value(expected.trace).unwrap(),
            serde_json::to_value(actual.trace).unwrap()
        );
        assert_eq!(expected.counters, actual.counters);
        let reference_digest = logical_digest(&reference).unwrap();
        assert_eq!(resident.logical_digest().unwrap(), reference_digest);
        assert_eq!(resident.counters(), reference.counters);
        assert_eq!(resident.seat_passes(), reference.seat_passes);
        assert_eq!(
            resident.next_deal().canonical_bytes(),
            reference.next_deal().canonical_bytes()
        );
        if [48, 96, 120].contains(&pass) {
            let metadata = resident.checkpoint_metadata().unwrap();
            if pass == 48 {
                let rows = resident.store().expand().unwrap();
                let position = rows
                    .windows(2)
                    .position(|pair| pair[0].key.path == pair[1].key.path && pair[1].key.actor < 5)
                    .expect("consecutive buckets for one public decision")
                    + 1;
                for (bad_actor, expected) in [
                    (true, "path decision identity mismatch"),
                    (false, "regenerated action ordering mismatch"),
                ] {
                    let mut malformed = rows.clone();
                    if bad_actor {
                        malformed[position].key.actor += 1;
                    } else {
                        malformed[position].actions.swap(0, 1);
                    }
                    let store = ResidentStore::import(
                        namespace(identity),
                        resident_limits,
                        &malformed,
                        pass,
                        pass,
                    )
                    .unwrap();
                    assert!(matches!(
                        ResidentRun::from_checkpoint(
                            store, &metadata, identity, limits, resident_limits, &rules,
                            &reference_digest,
                        ),
                        Err(TrainError::Invalid(reason)) if reason == expected
                    ));
                }
            }
            let receipt = publish(
                &writer,
                resident.store(),
                metadata,
                reference_digest.clone(),
                parent,
                2,
                1 << 30,
                |_| Ok(16 << 30),
            )
            .unwrap();
            let published = receipt.identity;
            let pointer = std::fs::read(checkpoints.join("CURRENT")).unwrap();
            drop(resident);
            drop(writer);
            drop(resident_cache);
            // Recover only from native bytes. The old resident arena and
            // assignment cache no longer exist at either restart.
            let restored = recover(
                &checkpoints,
                namespace(identity),
                resident_limits,
                |manifest| {
                    ResidentRun::validate_checkpoint_metadata(&manifest.trainer, identity, limits)
                        .map_err(|_| CodecError::Invalid("trainer checkpoint metadata"))
                },
                |store, manifest| {
                    let (run, timings) = ResidentRun::from_checkpoint_with_profile_timed(
                        store,
                        &manifest.trainer,
                        identity,
                        limits,
                        resident_limits,
                        &rules,
                        &manifest.logical_digest,
                        [4; 3],
                    )
                    .map_err(|_| CodecError::Invalid("trainer checkpoint state"))?;
                    let expected_replays =
                        if std::env::var("RINNEGAN_M11_5_BASELINE_REPLAY").as_deref() == Ok("1") {
                            run.store().row_count()
                        } else {
                            let rows = run.store().expand().unwrap();
                            1 + rows
                                .windows(2)
                                .filter(|pair| pair[0].key.path != pair[1].key.path)
                                .count()
                        };
                    assert_eq!(timings.legality_replays, expected_replays as u64);
                    Ok(run)
                },
            )
            .unwrap();
            assert!(!restored.receipt.fallback);
            assert_eq!(restored.receipt.identity, published);
            assert_eq!(restored.receipt.next_pass, pass);
            assert_eq!(std::fs::read(checkpoints.join("CURRENT")).unwrap(), pointer);

            resident = restored.value;
            assert_eq!(resident.logical_digest().unwrap(), reference_digest);
            assert_eq!(resident.generation(), pass);
            let metrics = resident.metrics();
            assert_eq!(metrics.rows, reference.rows.len());
            assert_eq!(
                metrics.payload_slots,
                reference
                    .rows
                    .values()
                    .map(|r| r.regrets.len())
                    .sum::<usize>()
            );
            resident_limits.ledger.check(metrics.allocated).unwrap();
            assert_eq!(resident.seat_passes(), reference.seat_passes);
            assert_eq!(
                resident.next_deal().canonical_bytes(),
                reference.next_deal().canonical_bytes()
            );
            parent = Some(published);
            writer = WriterLock::acquire(&run_path).unwrap();
            resident_cache = AssignmentCache::new(limits.cache_bytes).unwrap();
            println!(
                "RESIDENT_RECOVERY_BOUNDARY={}",
                serde_json::json!({
                    "next_pass":pass,
                    "logical_digest":reference_digest,
                    "rows":metrics.rows,
                    "slots":metrics.payload_slots,
                    "seat_passes":resident.seat_passes(),
                    "next_deal":resident.next_deal().canonical_bytes(),
                    "allocated":metrics.allocated
                })
            );
        }
    }

    assert_eq!(resident.store().row_count(), 277);
    assert_eq!(resident.counters().terminals, 552);
    assert_eq!(resident.seat_passes(), [20; 6]);
    assert_eq!(
        resident.logical_digest().unwrap(),
        "9393318721663fac9772592d187b8c41c23ec028e191a56f53614ac19e987645"
    );
    let expected_path = directory.path().join("reference.policy");
    let actual_path = directory.path().join("native.policy");
    let expected = export_policy(&expected_path, &reference).unwrap();
    let actual = export_resident_policy(&actual_path, &resident).unwrap();
    assert_eq!(expected.policy_digest, actual.policy_digest);
    assert_eq!(expected.file_checksum, actual.file_checksum);
    assert_eq!(
        std::fs::read(&expected_path).unwrap(),
        std::fs::read(&actual_path).unwrap()
    );
    assert_eq!(
        actual.policy_digest,
        "0cf29fe757572c6f4c4677308260200e129ef3b52d46a1df9162d1037a5a772d"
    );
    // Drop the trainer before independent inference reads its own policy.
    drop(resident);
    let expected_policy = load_policy(&expected_path, &identity, &limits).unwrap();
    let actual_policy = load_policy(&actual_path, &identity, &limits).unwrap();
    let expected_play = play(&expected_policy, &rules, &model, 29, 0).unwrap();
    let actual_play = play(&actual_policy, &rules, &model, 29, 0).unwrap();
    assert_eq!(
        serde_json::to_value(expected_play).unwrap(),
        serde_json::to_value(actual_play).unwrap()
    );
}
