use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
    cache::AssignmentCache,
};
use rinnegan_store::{
    ResidentLimits,
    codec::CodecError,
    publish::{WriterLock, publish},
    restore::recover,
};
use rinnegan_trainer::{
    RunIdentity, RunLimits, SerialRun,
    adapter::reference_rules,
    epoch::{Delivery, EpochOptions, contract},
    policy::{export_resident_policy, load_policy, load_policy_with_profile},
    resident::{ResidentRun, namespace_with_buckets},
    simulate::play,
};

fn test_limits() -> ResidentLimits {
    let mut resident = ResidentLimits::micro_r1();
    resident.ledger.workers = 384 << 20;
    resident.ledger.merge = 128 << 20;
    resident.ledger.cards = 64 << 20;
    resident
}

fn fixture(buckets: [u16; 3], root: &std::path::Path) -> VerifiedArtifact {
    build_artifact(
        &root.join("cards/manifest.json"),
        ArtifactSpec {
            seed: 17,
            buckets,
            training_count: 128,
            held_out_count: 32,
            card_budget_bytes: 32 << 20,
        },
    )
    .unwrap()
}

fn identity(model: &VerifiedArtifact, epoch_passes: u64) -> RunIdentity {
    RunIdentity {
        experiment: *blake3::hash(contract(epoch_passes).unwrap().as_bytes()).as_bytes(),
        rules: *reference_rules().unwrap().fingerprint().as_bytes(),
        menu: *MenuId::SmallV1.digest().as_bytes(),
        artifact: model.identity(),
        seed: 17,
        stop_after_passes: epoch_passes * 2,
    }
}

#[test]
fn benchmark_schedule_matches_independent_frozen_oracle() {
    let temp = tempfile::tempdir().unwrap();
    let model = fixture([4; 3], temp.path());
    let identity = identity(&model, 384);
    let limits = RunLimits::default();
    let rules = reference_rules().unwrap();
    let mut oracle = SerialRun::new(identity, limits).unwrap();
    let mut cache = AssignmentCache::new(limits.cache_bytes).unwrap();
    let mut traces = Vec::new();
    let mut expected = Vec::new();
    for _ in 0..2 {
        traces.push(
            oracle
                .run_frozen_epoch_reference_with_schedule(&rules, &model, &mut cache, 384)
                .unwrap(),
        );
        expected.push(oracle.clone());
    }
    let mut digests = Vec::new();
    for workers in [1, 8, 16, 32] {
        let mut run =
            ResidentRun::new_r1_with_schedule(identity, limits, test_limits(), 384).unwrap();
        let mut actual = Vec::new();
        for index in 0..2 {
            let report = run
                .run_epoch_with_options(
                    &rules,
                    &model,
                    workers,
                    EpochOptions {
                        delivery: Delivery::Reversed,
                        ..EpochOptions::default()
                    },
                )
                .unwrap();
            assert_eq!(report.active_workers, workers);
            assert_eq!(report.delivery_order, (0..64).rev().collect::<Vec<_>>());
            assert_eq!(report.trace_digests, traces[index]);
            let rows = run.expand_reference().unwrap();
            assert_eq!(rows.counters, expected[index].counters);
            assert_eq!(rows.seat_passes, expected[index].seat_passes);
            assert_eq!(
                rows.rows.keys().collect::<Vec<_>>(),
                expected[index].rows.keys().collect::<Vec<_>>()
            );
            for (key, row) in rows.rows.iter() {
                let other = &expected[index].rows[key];
                assert_eq!(row.actions, other.actions);
                let bits = |row: &rinnegan_trainer::Row| {
                    row.regrets
                        .iter()
                        .map(|value| value.to_bits())
                        .collect::<Vec<_>>()
                };
                assert_eq!(bits(row), bits(other));
            }
            actual.push(run.logical_digest().unwrap());
        }
        assert_eq!(run.seat_passes(), [128; 6]);
        if digests.is_empty() {
            digests = actual;
        } else {
            assert_eq!(digests, actual);
        }
    }
}

#[test]
fn local12_profile_recovery_and_policy_keep_exact_bucket_identity() {
    let temp = tempfile::tempdir().unwrap();
    let model = fixture([12; 3], temp.path());
    let identity = identity(&model, 384);
    let rules = reference_rules().unwrap();
    let limits = RunLimits::default();
    let resident = test_limits();
    let mut first =
        ResidentRun::new_r1_with_profile(identity, limits, resident, 384, [12; 3]).unwrap();
    let mut control =
        ResidentRun::new_r1_with_profile(identity, limits, resident, 384, [12; 3]).unwrap();
    assert!(ResidentRun::new_r1_with_profile(identity, limits, resident, 192, [12; 3]).is_err());
    let mut micro = ResidentRun::new_r1_with_schedule(identity, limits, resident, 384).unwrap();
    assert!(micro.run_epoch(&rules, &model, 1).is_err());
    assert_eq!(micro.next_pass(), 0);

    let one = control.run_epoch(&rules, &model, 1).unwrap();
    let many = first.run_epoch(&rules, &model, 32).unwrap();
    assert_eq!(one.trace_digests, many.trace_digests);
    let digest = first.logical_digest().unwrap();
    assert_eq!(digest, control.logical_digest().unwrap());
    assert_eq!(first.next_pass(), 384);
    let metadata = first.checkpoint_metadata().unwrap();
    assert_eq!(metadata["epoch_passes"], 384);
    let mut forged = metadata.clone();
    forged["epoch_passes"] = 96.into();
    assert!(ResidentRun::validate_checkpoint_metadata(&forged, identity, limits).is_err());

    let run_path = temp.path().join("run");
    std::fs::create_dir(&run_path).unwrap();
    let writer = WriterLock::acquire(&run_path).unwrap();
    publish(
        &writer,
        first.store(),
        metadata,
        digest.clone(),
        None,
        2,
        1 << 30,
        |_| Ok(16 << 30),
    )
    .unwrap();
    drop(first);
    drop(writer);
    let restored = recover(
        &run_path.join("checkpoints"),
        namespace_with_buckets(identity, [12; 3]).unwrap(),
        resident,
        |manifest| {
            ResidentRun::validate_checkpoint_metadata(&manifest.trainer, identity, limits)
                .map_err(|_| CodecError::Invalid("trainer metadata"))
        },
        |store, manifest| {
            ResidentRun::from_checkpoint_with_profile(
                store,
                &manifest.trainer,
                identity,
                limits,
                resident,
                &rules,
                &manifest.logical_digest,
                [12; 3],
            )
            .map_err(|_| CodecError::Invalid("trainer checkpoint state"))
        },
    )
    .unwrap();
    let mut first = restored.value;
    assert_eq!(first.epoch_passes(), 384);
    assert_eq!(first.logical_digest().unwrap(), digest);
    assert_eq!(
        first.run_epoch(&rules, &model, 8).unwrap().trace_digests,
        control.run_epoch(&rules, &model, 1).unwrap().trace_digests
    );
    assert_eq!(
        first.logical_digest().unwrap(),
        control.logical_digest().unwrap()
    );

    let policy_path = temp.path().join("local12-policy.bin");
    export_resident_policy(&policy_path, &first).unwrap();
    let policy = load_policy_with_profile(&policy_path, &identity, &limits, [12; 3]).unwrap();
    assert!(
        policy
            .rows()
            .iter()
            .any(|row| row.key.street != rinnegan_game::Street::Preflop && row.key.bucket >= 4)
    );
    assert!(load_policy(&policy_path, &identity, &limits).is_err());
    play(&policy, &rules, &model, 29, 0).unwrap();
}
