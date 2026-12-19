use std::{fs, path::Path};

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
    cache::AssignmentCache,
};
use rinnegan_cards::{Deck, deal};
use rinnegan_game::{Action, Chips, HandContext, PublicState, Seat, ValidatedRules, apply};
use rinnegan_trainer::{
    Row, RunIdentity, RunLimits, SerialRun,
    adapter::{decision_key, reference_rules},
    digest::logical_digest,
    micro_io::{load_checkpoint, save_checkpoint},
    policy::{LookupCategory, PolicyError, export_policy, load_policy, observed_ordinal},
    simulate::play_deal,
};
use serde_json::json;

struct Fixture {
    rules: ValidatedRules,
    model: VerifiedArtifact,
    identity: RunIdentity,
    limits: RunLimits,
}

fn fixture(dir: &Path) -> Fixture {
    let rules = reference_rules().unwrap();
    let model = build_artifact(
        &dir.join("cards/manifest.json"),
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
        experiment: *blake3::hash(b"phase13-reference-fixture").as_bytes(),
        rules: *rules.fingerprint().as_bytes(),
        menu: *MenuId::SmallV1.digest().as_bytes(),
        artifact: model.identity(),
        seed: 17,
        stop_after_passes: 120,
    };
    Fixture {
        rules,
        model,
        identity,
        limits: RunLimits::default(),
    }
}

fn advance(run: &mut SerialRun, fixture: &Fixture, boundary: u64) -> Vec<String> {
    let mut cache = AssignmentCache::new(fixture.limits.cache_bytes).unwrap();
    let mut digests = Vec::new();
    while run.next_pass < boundary {
        let report = run
            .run_pass(&fixture.rules, &fixture.model, &mut cache, false)
            .unwrap();
        digests.push(report.trace_digest);
    }
    digests
}

fn new_run(f: &Fixture) -> SerialRun {
    SerialRun::new(f.identity, f.limits).unwrap()
}

fn directory_inventory(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

#[test]
fn split_run() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = fixture(dir.path());
    let mut uninterrupted = new_run(&fixture);
    let initial_traces = advance(&mut uninterrupted, &fixture, 48);
    let digest48 = logical_digest(&uninterrupted).unwrap();
    let continuation_traces = advance(&mut uninterrupted, &fixture, 120);
    let mut segment = new_run(&fixture);
    assert_eq!(advance(&mut segment, &fixture, 48), initial_traces);
    assert_eq!(logical_digest(&segment).unwrap(), digest48);
    assert_eq!(segment.seat_passes, [8; 6]);

    let checkpoint = dir.path().join("checkpoint");
    save_checkpoint(&checkpoint, &segment).unwrap();
    let inventory = directory_inventory(&checkpoint);
    let next_deal48 = segment.next_deal().canonical_bytes();
    drop(segment);

    let restored = load_checkpoint(&checkpoint, &fixture.identity, &fixture.limits).unwrap();
    assert_eq!(logical_digest(&restored).unwrap(), digest48);
    assert_eq!(restored.next_deal().canonical_bytes(), next_deal48);
    assert_eq!(directory_inventory(&checkpoint), inventory);
    drop(restored);

    let mut resumed = load_checkpoint(&checkpoint, &fixture.identity, &fixture.limits).unwrap();
    assert_eq!(advance(&mut resumed, &fixture, 120), continuation_traces);
    assert_eq!(uninterrupted.next_pass, 120);
    assert_eq!(resumed.next_pass, 120);
    assert_eq!(uninterrupted.seat_passes, [20; 6]);
    assert_eq!(resumed.seat_passes, [20; 6]);
    assert_eq!(uninterrupted.counters, resumed.counters);
    assert_eq!(uninterrupted.rows, resumed.rows);
    let digest120 = logical_digest(&uninterrupted).unwrap();
    assert_eq!(logical_digest(&resumed).unwrap(), digest120);
    assert_eq!(
        uninterrupted.next_deal().canonical_bytes(),
        resumed.next_deal().canonical_bytes()
    );

    let a_path = dir.path().join("a.policy");
    let b_path = dir.path().join("b.policy");
    let a = export_policy(&a_path, &uninterrupted).unwrap();
    let b = export_policy(&b_path, &resumed).unwrap();
    let a_bytes = fs::read(&a_path).unwrap();
    assert_eq!(a_bytes, fs::read(&b_path).unwrap());
    assert_eq!(a.file_checksum, blake3::hash(&a_bytes).to_hex().as_str());
    assert_eq!(a.policy_digest, b.policy_digest);
    let policy = load_policy(&a_path, &fixture.identity, &fixture.limits).unwrap();
    for ((key, row), policy_row) in uninterrupted.rows.iter().zip(policy.rows()) {
        assert_eq!(key, &policy_row.key);
        assert_eq!(row.actions, policy_row.actions);
        // Independently recompute from committed regrets in order.
        let sum: f64 = row.regrets.iter().map(|r| r.max(0.0)).sum();
        let expected: Vec<_> = row
            .regrets
            .iter()
            .map(|r| {
                if sum == 0.0 {
                    (1.0 / row.actions.len() as f64) as f32
                } else {
                    (r.max(0.0) / sum) as f32
                }
            })
            .collect();
        assert_eq!(
            expected.iter().map(|p| p.to_bits()).collect::<Vec<_>>(),
            policy_row
                .probabilities
                .iter()
                .map(|p| p.to_bits())
                .collect::<Vec<_>>()
        );
    }
    println!(
        "PHASE13_SPLIT_RUN={}",
        json!({
            "boundary48": digest48, "boundary120": digest120, "policy": a.policy_digest,
            "rows": a.rows, "rows_by_street": a.rows_by_street, "next_pass": 120,
            "seat_passes": resumed.seat_passes, "next_deal": resumed.next_deal().canonical_bytes(),
            "initial_traces": initial_traces, "continuation_traces": continuation_traces,
            "zero_work_unchanged": true
        })
    );
}

#[test]
fn bad_resume() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = fixture(dir.path());
    let mut run = new_run(&fixture);
    advance(&mut run, &fixture, 4);
    let checkpoint = dir.path().join("checkpoint");
    let receipt = save_checkpoint(&checkpoint, &run).unwrap();
    let original = directory_inventory(&checkpoint);
    let digest = logical_digest(&run).unwrap();
    let bytes = fs::read(&receipt.path).unwrap();
    let mut damaged = bytes.clone();
    let index = damaged.len() / 2;
    damaged[index] ^= 1;
    let corrupt = dir.path().join("corrupt.bin");
    fs::write(&corrupt, damaged).unwrap();
    assert!(load_checkpoint(&corrupt, &fixture.identity, &fixture.limits).is_err());
    let mut wrong_menu = fixture.identity;
    wrong_menu.menu = *MenuId::WideV1.digest().as_bytes();
    assert!(load_checkpoint(&checkpoint, &wrong_menu, &fixture.limits).is_err());
    let mut wrong_artifact = fixture.identity;
    wrong_artifact.artifact[0] ^= 1;
    assert!(load_checkpoint(&checkpoint, &wrong_artifact, &fixture.limits).is_err());

    let exported_path = dir.path().join("policy.bin");
    let export = export_policy(&exported_path, &run).unwrap();
    let exported_bytes = fs::read(&exported_path).unwrap();
    let second_export = export_policy(&exported_path, &run).unwrap();
    assert_eq!(export.file_checksum, second_export.file_checksum);
    assert_eq!(fs::read(&exported_path).unwrap(), exported_bytes);

    // Explicit destinations must never replace a checkpoint, immutable card
    // manifest or other unrelated file, even when a caller chooses its path.
    let manifest = dir.path().join("cards/manifest.json");
    let card_bytes = fs::read(&manifest).unwrap();
    assert!(export_policy(&manifest, &run).is_err());
    assert_eq!(fs::read(&manifest).unwrap(), card_bytes);
    assert!(export_policy(&receipt.path, &run).is_err());
    assert_eq!(fs::read(&receipt.path).unwrap(), bytes);
    assert!(export_policy(&checkpoint, &run).is_err());
    assert!(load_policy(&checkpoint, &fixture.identity, &fixture.limits).is_err());
    #[cfg(unix)]
    {
        let link = dir.path().join("policy-link.bin");
        std::os::unix::fs::symlink(&exported_path, &link).unwrap();
        assert!(export_policy(&link, &run).is_err());
        assert!(load_policy(&link, &fixture.identity, &fixture.limits).is_err());
        assert_eq!(fs::read(&exported_path).unwrap(), exported_bytes);
    }
    let other = dir.path().join("other.bin");
    fs::write(&other, b"unrelated").unwrap();
    assert!(export_policy(&other, &run).is_err());
    assert_eq!(fs::read(&other).unwrap(), b"unrelated");
    assert!(load_checkpoint(&exported_path, &fixture.identity, &fixture.limits).is_err());
    assert!(load_policy(&receipt.path, &fixture.identity, &fixture.limits).is_err());
    assert!(load_policy(&exported_path, &wrong_artifact, &fixture.limits).is_err());

    let mut policy_bytes = fs::read(&exported_path).unwrap();
    policy_bytes[0] ^= 1;
    let invalid_policy = dir.path().join("invalid-policy.bin");
    fs::write(&invalid_policy, policy_bytes).unwrap();
    assert!(load_policy(&invalid_policy, &fixture.identity, &fixture.limits).is_err());

    // Pin the v1 policy wire layout and re-sign tampered semantic records.
    // Header: 8-byte magic, literal contract, 4x32 identities, seed and stop,
    // boundary, row count and 4x street row counts.
    let original_policy = fs::read(&exported_path).unwrap();
    let row_start = 8
        + b"current-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-v1".len()
        + 4 * 32
        + 2 * 8
        + 2 * 8
        + 4 * 8;
    let path_len = u16::from_le_bytes(
        original_policy[row_start..row_start + 2]
            .try_into()
            .unwrap(),
    ) as usize;
    let width_index = row_start + 2 + path_len * 2 + 4;
    let width = usize::from(original_policy[width_index]);
    assert!(width >= 2);
    let actions_start = width_index + 1;
    let probabilities_start = actions_start + 9 * width;
    let resign = |bytes: &mut [u8]| {
        let footer = bytes.len() - 32;
        let hash = blake3::hash(&bytes[..footer]);
        bytes[footer..].copy_from_slice(hash.as_bytes());
    };
    let mut zero_mass = original_policy.clone();
    zero_mass[probabilities_start..probabilities_start + width * 4].fill(0);
    resign(&mut zero_mass);
    fs::write(&invalid_policy, zero_mass).unwrap();
    assert!(matches!(
        load_policy(&invalid_policy, &fixture.identity, &fixture.limits),
        Err(PolicyError::Invalid("probability width, mass or value"))
    ));

    let mut swapped_actions = original_policy;
    for offset in 0..9 {
        swapped_actions.swap(actions_start + offset, actions_start + 9 + offset);
    }
    resign(&mut swapped_actions);
    fs::write(&invalid_policy, swapped_actions).unwrap();
    assert!(load_policy(&invalid_policy, &fixture.identity, &fixture.limits).is_err());
    assert_eq!(directory_inventory(&checkpoint), original);
    assert_eq!(logical_digest(&run).unwrap(), digest);
    assert_eq!(
        logical_digest(&load_checkpoint(&checkpoint, &fixture.identity, &fixture.limits).unwrap())
            .unwrap(),
        digest
    );
    println!(
        "PHASE13_BAD_RESUME={}",
        json!({
            "corrupt_record_rejected":true, "wrong_menu_rejected":true, "wrong_artifact_rejected":true,
            "policy_as_checkpoint_rejected":true, "checkpoint_as_policy_rejected":true,
            "checksummed_zero_mass_rejected":true, "checksummed_swapped_actions_rejected":true,
            "export_idempotent":true, "existing_outputs_preserved":true,
            "generation_unchanged":true, "digest":digest
        })
    );
}

#[test]
fn independent_play() {
    let reader = tempfile::tempdir().unwrap();
    let training = tempfile::tempdir().unwrap();
    let fixture = fixture(reader.path());
    // Deliberate one-row fixture pins an independently known nonuniform
    // policy on a fixed deck. The full trained 120-pass export is exercised by
    // split_run and the fresh CLI subprocess demonstration.
    let fixed = Deck::from_ids(std::array::from_fn(|i| i as u8))
        .unwrap()
        .deal();
    let context = HandContext::new("independent-fixed-deck", fixed.clone()).unwrap();
    let state = PublicState::with_context(&fixture.rules, &context).unwrap();
    let mut cache = AssignmentCache::new(fixture.limits.cache_bytes).unwrap();
    let key = decision_key(&state, &context, Seat::Utg, &[], &fixture.model, &mut cache).unwrap();
    let menu = MenuId::SmallV1.generate(&state, Seat::Utg).unwrap();
    let actions = menu.actions().to_vec();
    let mut regrets = vec![-2.0; actions.len()];
    let call_index = actions
        .iter()
        .position(|action| *action == Action::Call)
        .unwrap();
    regrets[call_index] = 3.0;
    let mut run = new_run(&fixture);
    run.next_pass = 4;
    run.seat_passes = [1, 1, 1, 1, 0, 0];
    run.counters.terminals = 4 + actions.len() as u64 - 1;
    run.counters.streets[0].target_visits = 1;
    run.counters.streets[0].new_rows = 1;
    run.counters.streets[0].assignments = 1;
    run.counters.streets[0].action_slots = actions.len() as u64;
    run.rows.insert(
        key,
        Row {
            actions: actions.clone(),
            regrets,
        },
    );
    run.validate_run().unwrap();
    let temp_policy = training.path().join("export.policy");
    let receipt = export_policy(&temp_policy, &run).unwrap();
    let isolated = reader.path().join("export.policy");
    fs::copy(&temp_policy, &isolated).unwrap();
    drop(run);
    training.close().unwrap();

    let policy = load_policy(&isolated, &fixture.identity, &fixture.limits).unwrap();
    let exact = policy
        .lookup(&state, &context, &fixture.rules, &fixture.model, &mut cache)
        .unwrap();
    assert_eq!(exact.category, LookupCategory::Exact);
    assert_eq!(exact.actions, actions);
    assert_eq!(
        exact.probabilities,
        (0..actions.len())
            .map(|i| if i == call_index { 1.0 } else { 0.0 })
            .collect::<Vec<_>>()
    );

    let changed = (0..169)
        .find_map(|index| {
            let changed = HandContext::new("other-visible-class", deal(202, index)).unwrap();
            let changed_state = PublicState::with_context(&fixture.rules, &changed).unwrap();
            let lookup = policy
                .lookup(
                    &changed_state,
                    &changed,
                    &fixture.rules,
                    &fixture.model,
                    &mut cache,
                )
                .unwrap();
            (lookup.category == LookupCategory::UnseenBucket).then_some(lookup)
        })
        .expect("independent class fixture yields an unseen bucket");
    assert!(changed.probabilities.windows(2).all(|p| p[0] == p[1]));
    let next = apply(&state, Seat::Utg, Action::Call).unwrap();
    let unseen = policy
        .lookup(&next, &context, &fixture.rules, &fixture.model, &mut cache)
        .unwrap();
    assert_eq!(unseen.category, LookupCategory::UnseenHistory);
    assert!(unseen.probabilities.windows(2).all(|p| p[0] == p[1]));
    assert!(matches!(
        observed_ordinal(&state, Action::RaiseTo(Chips::new(300))),
        Err(PolicyError::OffTree(_))
    ));
    assert!(
        policy
            .lookup(
                &state,
                &HandContext::new("wrong", deal(99, 0)).unwrap(),
                &fixture.rules,
                &fixture.model,
                &mut cache
            )
            .is_err()
    );

    let report = play_deal(&policy, &fixture.rules, &fixture.model, fixed, 202, 7).unwrap();
    assert_eq!(report.final_stacks.iter().sum::<u64>(), 60_000);
    assert_eq!(report.utilities.iter().sum::<i64>(), 0);
    assert_eq!(report.actions[0].lookup.category, LookupCategory::Exact);
    assert_eq!(report.actions[0].chosen, Action::Call);
    assert_eq!(report.policy_digest, receipt.policy_digest);
    for action in &report.actions {
        assert_eq!(
            action.lookup.actions[usize::from(action.ordinal)],
            action.chosen
        );
    }
    println!(
        "PHASE13_INDEPENDENT_PLAY={}",
        json!({
            "policy": receipt.policy_digest, "fixture_exact": exact, "fixture_unseen_bucket": changed,
            "fixture_unseen_history": unseen, "off_tree_rejected":true, "incompatible_rejected":true,
            "training_files_inaccessible":true, "report": report,
        })
    );
}
