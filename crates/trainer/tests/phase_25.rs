use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
};
use rinnegan_arena::branch_occupancy::{DecisionEvidence, recommendation};
use rinnegan_game::ValidatedRules;
use rinnegan_store::{
    Namespace, ResidentLimits, ResidentStore,
    codec::CodecError,
    publish::{WriterLock, publish},
    restore::recover,
};
use rinnegan_trainer::{
    RunIdentity, RunLimits,
    adapter::reference_rules,
    resident::{ResidentRun, namespace, namespace_with_buckets},
};
use serde_json::{Value, json};

const EPOCH: u64 = 96;

fn fixture(root: &Path, buckets: [u16; 3]) -> VerifiedArtifact {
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

fn identity(model: &VerifiedArtifact, rules: &ValidatedRules) -> RunIdentity {
    let mut experiment = blake3::Hasher::new();
    experiment.update(b"phase25-r1-compatibility-v1");
    experiment.update(&model.identity());
    RunIdentity {
        experiment: *experiment.finalize().as_bytes(),
        rules: *rules.fingerprint().as_bytes(),
        menu: *MenuId::SmallV1.digest().as_bytes(),
        artifact: model.identity(),
        seed: 17,
        stop_after_passes: 2 * EPOCH,
    }
}

fn inventory(root: &Path) -> BTreeMap<PathBuf, Option<blake3::Hash>> {
    fn visit(root: &Path, directory: &Path, files: &mut BTreeMap<PathBuf, Option<blake3::Hash>>) {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                files.insert(relative, None);
                visit(root, &path, files);
            } else {
                assert!(kind.is_file());
                files.insert(relative, Some(blake3::hash(&fs::read(path).unwrap())));
            }
        }
    }

    let mut files = BTreeMap::new();
    visit(root, root, &mut files);
    files
}

fn save(directory: &Path, run: &ResidentRun) {
    fs::create_dir(directory).unwrap();
    let lock = WriterLock::acquire(directory).unwrap();
    publish(
        &lock,
        run.store(),
        run.checkpoint_metadata().unwrap(),
        run.logical_digest().unwrap(),
        None,
        2,
        0,
        |_| Ok(u64::MAX),
    )
    .unwrap();
}

fn restore(
    directory: &Path,
    identity: RunIdentity,
    resident: ResidentLimits,
    rules: &ValidatedRules,
) -> ResidentRun {
    let limits = RunLimits::default();
    let restored = recover(
        &directory.join("checkpoints"),
        namespace_with_buckets(identity, [12; 3]).unwrap(),
        resident,
        |manifest| {
            ResidentRun::validate_checkpoint_metadata(&manifest.trainer, identity, limits)
                .map_err(|_| CodecError::Incompatible("trainer metadata"))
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
                [12; 3],
            )
            .map_err(|_| CodecError::Invalid("trainer checkpoint state"))
        },
    )
    .unwrap();
    assert!(!restored.receipt.fallback);
    restored.value
}

#[test]
fn model_change() {
    let directory = tempfile::tempdir().unwrap();
    let original_model_path = directory.path().join("model12");
    let changed_model_path = directory.path().join("model24");
    let model12 = fixture(&original_model_path, [12; 3]);
    let model24 = fixture(&changed_model_path, [24; 3]);
    let rules = reference_rules().unwrap();
    let original_identity = identity(&model12, &rules);
    let changed_identity = identity(&model24, &rules);
    assert_ne!(original_identity.artifact, changed_identity.artifact);
    assert_ne!(original_identity.experiment, changed_identity.experiment);
    let limits = RunLimits::default();
    let resident = ResidentLimits::micro_r1();
    // The current profile admission refuses 24 buckets. The store can still
    // construct the proposed namespace for an explicit codec compatibility check.
    assert!(matches!(
        ResidentRun::new_r1_with_profile(changed_identity, limits, resident, EPOCH, [24; 3]),
        Err(rinnegan_trainer::TrainError::Invalid(
            "unsupported trainer bucket profile"
        ))
    ));
    let changed_namespace = Namespace {
        buckets: [169, 24, 24, 24],
        ..namespace(changed_identity)
    };
    let fresh = ResidentStore::new(changed_namespace, resident).unwrap();
    assert_eq!(fresh.next_pass(), 0);
    assert_eq!(fresh.row_count(), 0);
    drop(fresh);

    let mut run =
        ResidentRun::new_r1_with_profile(original_identity, limits, resident, EPOCH, [12; 3])
            .unwrap();
    run.run_epoch(&rules, &model12, 1).unwrap();
    assert_eq!(run.next_pass(), EPOCH);
    assert!(run.store().row_count() > 0);
    let original_digest = run.logical_digest().unwrap();
    let original = directory.path().join("original");
    save(&original, &run);
    drop(run);

    let original_files = inventory(&original);
    let original_model_files = inventory(&original_model_path);
    // Compatibility rejection must precede trainer metadata and state callbacks.
    let rejected = recover(
        &original.join("checkpoints"),
        changed_namespace,
        resident,
        |_| panic!("incompatible namespace reached metadata validation"),
        |_, _| -> Result<(), CodecError> {
            panic!("incompatible namespace reached state validation")
        },
    );
    assert!(matches!(
        rejected,
        Err(CodecError::Incompatible("resident namespace"))
    ));
    assert_eq!(original_files, inventory(&original));
    assert_eq!(original_model_files, inventory(&original_model_path));

    let run = restore(&original, original_identity, resident, &rules);
    assert_eq!(run.logical_digest().unwrap(), original_digest);
    let metadata = run.checkpoint_metadata().unwrap();
    assert!(
        ResidentRun::validate_checkpoint_metadata(&metadata, changed_identity, limits).is_err()
    );
    let rows = run.store().expand().unwrap();
    let generation = run.generation();
    let next_pass = run.next_pass();
    let counters = run.counters();
    let seat_passes = run.seat_passes();
    drop(run);

    // Re-import only the small, verified fixture into larger capacities with
    // unchanged semantic namespace and boundary. Exact resume still uses the
    // original manifest capacities.
    let expanded_limits = ResidentLimits {
        payload_slots: resident.payload_slots * 2,
        slots_per_shard: resident.slots_per_shard * 2,
        prefix_nodes: resident.prefix_nodes * 2,
        prefix_slots: resident.prefix_slots * 2,
        ..resident
    };
    let expanded_store = ResidentStore::import(
        namespace_with_buckets(original_identity, [12; 3]).unwrap(),
        expanded_limits,
        &rows,
        generation,
        next_pass,
    )
    .unwrap();
    let expanded_run = ResidentRun::from_checkpoint_with_profile(
        expanded_store,
        &metadata,
        original_identity,
        limits,
        expanded_limits,
        &rules,
        &original_digest,
        [12; 3],
    )
    .unwrap();
    assert_eq!(expanded_run.logical_digest().unwrap(), original_digest);

    let expanded = directory.path().join("expanded");
    save(&expanded, &expanded_run);
    drop(expanded_run);
    let expanded_files = inventory(&expanded);
    let restored = restore(&expanded, original_identity, expanded_limits, &rules);
    assert_eq!(restored.store().limits(), expanded_limits);
    assert_eq!(restored.logical_digest().unwrap(), original_digest);
    assert_eq!(restored.next_pass(), next_pass);
    assert_eq!(restored.generation(), generation);
    assert_eq!(restored.identity(), original_identity);
    assert_eq!(restored.counters(), counters);
    assert_eq!(restored.seat_passes(), seat_passes);
    let restored_rows = restored.store().expand().unwrap();
    assert_eq!(restored_rows.len(), rows.len());
    for (before, after) in rows.iter().zip(restored_rows) {
        assert_eq!(before.key, after.key);
        assert_eq!(before.actions, after.actions);
        assert_eq!(
            before
                .regrets
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>(),
            after
                .regrets
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(original_files, inventory(&original));
    assert_eq!(original_model_files, inventory(&original_model_path));
    assert_eq!(expanded_files, inventory(&expanded));
    println!(
        "PHASE25_MODEL_CHANGE={}",
        json!({
            "source_model": blake3::Hash::from_bytes(original_identity.artifact).to_hex().to_string(),
            "changed_model": blake3::Hash::from_bytes(changed_identity.artifact).to_hex().to_string(),
            "source_buckets": [12, 12, 12],
            "changed_buckets": [24, 24, 24],
            "exact_resume_rejected": true,
            "trainer_24_profile_unadmitted": true,
            "original_unchanged": true,
            "rows": rows.len(),
            "next_pass": next_pass,
            "logical_digest": original_digest,
            "capacity_expansion_preserved_hash": true,
            "old_capacity": resident,
            "new_capacity": expanded_limits
        })
    );
}

fn read_floor(misses_per_pass: u64, bytes_per_miss: u64, passes_per_second: u64) -> Option<u64> {
    misses_per_pass
        .checked_mul(bytes_per_miss)?
        .checked_mul(passes_per_second)
}

#[test]
fn io_floor() {
    let rate = read_floor(2, 4096, 25_000);
    assert_eq!(rate, Some(204_800_000));
    assert_eq!(read_floor(0, 4096, 25_000), Some(0));
    assert_eq!(read_floor(u64::MAX, 4096, 25_000), None);
    assert_eq!(read_floor(u64::MAX, 1, 2), None);
    println!(
        "PHASE25_IO_FLOOR={}",
        json!({
            "misses_per_pass": 2,
            "bytes_per_miss": 4096,
            "passes_per_second": 25_000,
            "read_bytes_per_second": rate.unwrap(),
            "writes_included": false,
            "latency_included": false
        })
    );
}

#[test]
fn no_trigger() {
    let contract_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/decisions/release-qualification-v1.json");
    let contract_bytes = fs::read(&contract_path).unwrap();
    assert_eq!(
        contract_bytes,
        include_bytes!("../../../docs/decisions/release-qualification-v1.json")
    );
    let contract_digest = blake3::hash(&contract_bytes).to_hex().to_string();
    assert_eq!(
        contract_digest,
        "89eae9750c2b34999a57bd210ee0623cd2ad40b259a2cef96d241233b9266bc1"
    );
    let contract: Value = serde_json::from_slice(&contract_bytes).unwrap();
    assert_eq!(contract["profile"], "local12");
    assert_eq!(contract["variant"], "R1");
    assert_eq!(contract["regrets"], "f64");
    assert_eq!(contract["inference"], "f32");
    assert_eq!(contract["policy"], "current-v1");
    assert_eq!(contract["menu"], "M-small-v1");
    assert_eq!(contract["buckets"], json!([12, 12, 12]));
    assert_eq!(contract["seed"], 17);
    assert_eq!(contract["epoch_passes"], 96);
    assert_eq!(contract["phase23"]["promotion"], "unchanged");

    let decision = recommendation(&DecisionEvidence::default());
    assert!(!decision.recommend);
    assert_eq!(
        decision.reason,
        "missing measured trigger; measure both held-out batches and pooled confidence interval"
    );
    assert_eq!(fs::read(contract_path).unwrap(), contract_bytes);
    println!(
        "PHASE25_NO_TRIGGER={}",
        json!({
            "recommend": decision.recommend,
            "reason": decision.reason,
            "profile": contract["profile"],
            "release_contract_blake3": contract_digest,
            "release_unchanged": true
        })
    );
}
