use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, build_artifact},
    cache::AssignmentCache,
};
use rinnegan_store::capacity::ResidentLimits;
use rinnegan_trainer::{
    RunIdentity, RunLimits, SerialRun,
    adapter::reference_rules,
    digest::logical_digest,
    micro_io::{load_checkpoint, save_checkpoint},
    policy::{current_probabilities, export_policy},
    resident::ResidentRun,
};
use serde_json::json;

fn compare(reference: &SerialRun, resident: &ResidentRun) -> String {
    let expanded = resident.expand_reference().unwrap();
    assert_eq!(expanded.next_pass, reference.next_pass);
    assert_eq!(expanded.seat_passes, reference.seat_passes);
    assert_eq!(expanded.counters, reference.counters);
    assert_eq!(
        expanded.next_deal().canonical_bytes(),
        reference.next_deal().canonical_bytes()
    );
    assert_eq!(expanded.rows.len(), reference.rows.len());
    for ((expected_key, expected_row), (actual_key, actual_row)) in
        reference.rows.iter().zip(&expanded.rows)
    {
        assert_eq!(
            expected_key, actual_key,
            "path identity mismatch at pass {}",
            reference.next_pass
        );
        assert_eq!(
            expected_row.actions, actual_row.actions,
            "ordered action mismatch"
        );
        assert_eq!(
            expected_row
                .regrets
                .iter()
                .map(|r| r.to_bits())
                .collect::<Vec<_>>(),
            actual_row
                .regrets
                .iter()
                .map(|r| r.to_bits())
                .collect::<Vec<_>>(),
            "regret bits mismatch at pass {}",
            reference.next_pass
        );
    }
    let digest = logical_digest(reference).unwrap();
    assert_eq!(logical_digest(&expanded).unwrap(), digest);
    digest
}

#[test]
fn resident_parity() {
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
    assert_eq!(
        blake3::Hash::from(model.identity()).to_hex().as_str(),
        "4b389f854d201be83b17490def1ca99010519d45d4dd075fcccd9a5a64e80d04"
    );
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
    let mut reference = SerialRun::new(identity, limits).unwrap();
    let mut resident = ResidentRun::new(identity, limits, resident_limits).unwrap();
    let other = resident.metrics().allocated.other;
    let mut exact_metadata = resident_limits;
    exact_metadata.ledger.other = other - 1;
    assert!(matches!(
        ResidentRun::new(identity, limits, exact_metadata),
        Err(rinnegan_trainer::TrainError::Store(rinnegan_store::StoreError::Capacity {
            component: "other", required, available, ..
        })) if required == other as u64 && available == (other - 1) as u64
    ));
    exact_metadata.ledger.other = other;
    let exact = ResidentRun::new(identity, limits, exact_metadata).unwrap();
    assert_eq!(exact.metrics().allocated.other, other);
    drop(exact);
    let mut reference_cache = AssignmentCache::new(limits.cache_bytes).unwrap();
    let mut resident_cache = AssignmentCache::new(limits.cache_bytes).unwrap();
    let mut restored = None;
    let mut resumed_cache = AssignmentCache::new(limits.cache_bytes).unwrap();
    let mut digests = Vec::new();
    let mut trace_digests = Vec::new();
    let mut checkpoints = Vec::new();
    let mut resume_digest = None;
    let mut failure_evidence = None;
    for _ in 0..120 {
        // Both independently walk the same chance and opponent streams using
        // their own frozen row storage and generate their own staged deltas.
        let ref_pass = reference
            .run_pass(&rules, &model, &mut reference_cache, false)
            .unwrap();
        let res_pass = resident
            .run_pass(&rules, &model, &mut resident_cache, false)
            .unwrap();
        assert_eq!(
            ref_pass.trace_digest, res_pass.trace_digest,
            "first divergent pass {}",
            ref_pass.pass
        );
        assert_eq!(ref_pass.utility.to_bits(), res_pass.utility.to_bits());
        assert_eq!(ref_pass.counters, res_pass.counters);
        let digest = compare(&reference, &resident);
        if let Some(resumed) = restored.as_mut() {
            let resumed: &mut ResidentRun = resumed;
            let report = resumed
                .run_pass(&rules, &model, &mut resumed_cache, false)
                .unwrap();
            assert_eq!(report.trace_digest, ref_pass.trace_digest);
            assert_eq!(compare(&reference, resumed), digest);
        }
        let pass = reference.next_pass;
        digests.push(digest.clone());
        trace_digests.push(ref_pass.trace_digest);
        if [6, 12, 48, 120].contains(&pass) {
            checkpoints.push(json!({"next_pass":pass,"rows":reference.rows.len(),
                "slots":reference.rows.values().map(|row|row.regrets.len()).sum::<usize>(),
                "terminals":reference.counters.terminals,"logical_digest":digest}));
        }
        if pass == 48 {
            assert_eq!(
                digest,
                "d026a960dc47c553cdcc791bacfbb381195a24f2d29248cbac1ea03d45f510a4"
            );
            let checkpoint_dir = directory.path().join("checkpoint");
            save_checkpoint(&checkpoint_dir, &reference).unwrap();
            let imported = load_checkpoint(&checkpoint_dir, &identity, &limits).unwrap();
            let resumed = ResidentRun::from_reference(&imported, &rules, resident_limits).unwrap();
            assert_eq!(compare(&reference, &resumed), digest);

            // Exercise a live rejected pass with no spare payload after restore.
            // A fitting store imported from the unchanged boundary must retry
            // exactly the same deal and frozen policy.
            let tight = ResidentLimits {
                payload_slots: imported.rows.values().map(|row| row.regrets.len()).sum(),
                ..resident_limits
            };
            let mut failed = ResidentRun::from_reference(&imported, &rules, tight).unwrap();
            let mut failure_cache = AssignmentCache::new(limits.cache_bytes).unwrap();
            let mut control = imported.clone();
            for _ in 48..120 {
                let pass = failed.next_pass();
                let before = failed.metrics();
                let before_digest = compare(&control, &failed);
                match failed.run_pass(&rules, &model, &mut failure_cache, false) {
                    Ok(report) => {
                        let next = control
                            .run_pass(&rules, &model, &mut reference_cache, false)
                            .unwrap();
                        assert_eq!(report.trace_digest, next.trace_digest);
                        compare(&control, &failed);
                    }
                    Err(rinnegan_trainer::TrainError::Store(
                        rinnegan_store::StoreError::Capacity {
                            component,
                            required,
                            available,
                            ..
                        },
                    )) => {
                        let after = failed.metrics();
                        assert_eq!(failed.next_pass(), pass);
                        assert_eq!(after.physical_digest, before.physical_digest);
                        assert_eq!(before_digest, compare(&control, &failed));
                        let mut retry =
                            ResidentRun::from_reference(&control, &rules, resident_limits).unwrap();
                        let result = retry
                            .run_pass(&rules, &model, &mut failure_cache, false)
                            .unwrap();
                        let expected = control
                            .run_pass(&rules, &model, &mut reference_cache, false)
                            .unwrap();
                        assert_eq!(result.trace_digest, expected.trace_digest);
                        let retry_digest = compare(&control, &retry);
                        failure_evidence = Some(json!({
                            "attempted_pass":pass, "component":component, "required":required, "available":available,
                            "unchanged_physical_digest":before.physical_digest,
                            "unchanged_logical_digest":before_digest, "retry_digest":retry_digest,
                        }));
                        break;
                    }
                    Err(error) => panic!("unexpected capacity fixture failure: {error}"),
                }
            }
            assert!(
                failure_evidence.is_some(),
                "tight resident store must refuse a later pass"
            );
            resume_digest = Some(digest);
            restored = Some(resumed);
        }
    }
    let digest = digests.last().unwrap();
    assert_eq!(
        digest,
        "9393318721663fac9772592d187b8c41c23ec028e191a56f53614ac19e987645"
    );
    let expanded = resident.expand_reference().unwrap();
    let resumed = restored.unwrap().expand_reference().unwrap();
    for ((expected, actual), restored) in reference
        .rows
        .values()
        .zip(expanded.rows.values())
        .zip(resumed.rows.values())
    {
        let bits = |regrets: &[f64]| {
            current_probabilities(regrets)
                .unwrap()
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(bits(&expected.regrets), bits(&actual.regrets));
        assert_eq!(bits(&expected.regrets), bits(&restored.regrets));
    }
    let ref_export = export_policy(&directory.path().join("ref.policy"), &reference).unwrap();
    let resident_export = export_policy(&directory.path().join("res.policy"), &expanded).unwrap();
    let restored_export =
        export_policy(&directory.path().join("restored.policy"), &resumed).unwrap();
    assert_eq!(ref_export.policy_digest, resident_export.policy_digest);
    assert_eq!(ref_export.policy_digest, restored_export.policy_digest);
    assert_eq!(ref_export.file_checksum, resident_export.file_checksum);
    assert_eq!(ref_export.file_checksum, restored_export.file_checksum);
    assert_eq!(
        ref_export.policy_digest,
        "0cf29fe757572c6f4c4677308260200e129ef3b52d46a1df9162d1037a5a772d"
    );
    assert_eq!(reference.rows.len(), 277);
    assert_eq!(
        reference
            .rows
            .values()
            .map(|row| row.regrets.len())
            .sum::<usize>(),
        705
    );
    println!(
        "RESIDENT_PARITY={}",
        json!({
            "checkpoints":checkpoints,"pass_digests":digests,"trace_digests":trace_digests,
            "resume_boundary_48":resume_digest,"policy_digest":ref_export.policy_digest,
            "policy_file_checksum":ref_export.file_checksum,"next_deal":reference.next_deal().canonical_bytes(),
            "counters":reference.counters,"seat_passes":reference.seat_passes,
            "per_commit_comparison":"exact keys, actions, regret bits and counters",
        "live_capacity_refusal":failure_evidence,
        })
    );
}
