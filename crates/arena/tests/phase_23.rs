//! Phase 23 deterministic paired execution and statistical acceptance gates.
use std::fs;

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, build_artifact},
};
use rinnegan_arena::{
    Blueprint, Encoding, ReaderLimits,
    bootstrap::{BOOTSTRAP_SEED, GroupUtility, Superiority, analyze, classify_superiority},
    export::{ExportOptions, export},
    lineup::{Agent, Arena, GroupRecord, Rule, strategy_draw},
    lookup::generate_corpus,
};
use rinnegan_game::Seat;
use rinnegan_store::policy::{
    AVERAGED_CONTRACT, AVERAGED_MAGIC, AveragePolicyMode, AveragePolicyProvenance, DecisionKey,
    RunIdentity, reference_rules, write_actions, write_identity, write_key,
};

const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn identical_pair() {
    // A real, independently sealed policy row exercises the detached reader
    // and all deployed fallback paths without requiring qualification files.
    let directory = tempfile::tempdir().unwrap();
    let rules = reference_rules().unwrap();
    let model = build_artifact(
        &directory.path().join("model.json"),
        ArtifactSpec {
            seed: 17,
            buckets: [4; 3],
            training_count: 128,
            held_out_count: 32,
            card_budget_bytes: 8 * 1024 * 1024,
        },
    )
    .unwrap();
    let query = generate_corpus(&rules, 1722, 1).unwrap().remove(0);
    let (state, path, cards) = query.replay(&rules, 244).unwrap();
    let menu = MenuId::SmallV1.generate(&state, query.actor).unwrap();
    let mut bytes = AVERAGED_MAGIC.to_vec();
    bytes.extend_from_slice(AVERAGED_CONTRACT);
    write_identity(
        &mut bytes,
        &RunIdentity {
            experiment: [1; 32],
            artifact: model.identity(),
            rules: *rules.fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            seed: 17,
            stop_after_passes: 96,
        },
    )
    .unwrap();
    bytes.extend_from_slice(&96_u64.to_le_bytes());
    AveragePolicyProvenance {
        mode: AveragePolicyMode::PreflopOnly,
        window_start: 0,
        warmup_end: 0,
        first_boundary: 96,
        interval: 96,
        sample_count: 1,
        completed_samples: 1,
        parent_digest: None,
        preflop_digest: Some([2; 32]),
        postflop_digest: None,
    }
    .write(&mut bytes)
    .unwrap();
    for count in [1_u64, 1, 0, 0, 0] {
        bytes.extend_from_slice(&count.to_le_bytes());
    }
    write_key(
        &mut bytes,
        &DecisionKey {
            path,
            street: query.street,
            actor: query.actor,
            bucket: model.assign(&cards).unwrap().bucket,
        },
    )
    .unwrap();
    write_actions(&mut bytes, menu.actions()).unwrap();
    for index in 0..menu.actions().len() {
        bytes.extend_from_slice(
            &(if index == 1 { 1.0_f32 } else { 0.0 })
                .to_bits()
                .to_le_bytes(),
        );
    }
    bytes.push(0);
    let checksum = blake3::hash(&bytes);
    bytes.extend_from_slice(checksum.as_bytes());
    let source = directory.path().join("source.policy");
    fs::write(&source, bytes).unwrap();
    let artifact = directory.path().join("blueprint");
    export(
        &source,
        &artifact,
        &ExportOptions {
            limits: ReaderLimits::default(),
            buckets: [4; 3],
            variant: "R1".into(),
            variant_fingerprint: "ad27c3452e2b0922151124ff1810a5f95ab133240cbf910d6d69bf6bb18c1eaf"
                .into(),
            generation: "synthetic-96".into(),
            encoding: Encoding::F32,
            expected_source_digest: None,
            buffer_bytes: 65536,
        },
    )
    .unwrap();
    let blueprint = Blueprint::open(&artifact, ReaderLimits::default()).unwrap();
    let missing = directory.path().join("missing");
    assert!(Blueprint::open(&missing, ReaderLimits::default()).is_err());
    let agent = Agent::Blueprint(&blueprint);
    let arena = Arena::new(
        &rules,
        &model,
        "identical-pair",
        HASH,
        23002,
        23003,
        agent,
        agent,
        [
            Agent::Rule(Rule::Uniform),
            Agent::Rule(Rule::Passive),
            agent,
            agent,
            agent,
        ],
    )
    .unwrap();
    let group = arena.play_group(0, true).unwrap();
    assert_eq!(group.pairs.len() * 2, 12);
    assert_eq!(group.focal_count, 1);
    assert_eq!(group.differences(), [0; 6]);
    assert!(GroupUtility::from_record(&group).is_ok());
    assert!(GroupUtility::from_team_record(&group).is_err());
    for (rotation, pair) in group.pairs.iter().enumerate() {
        assert_eq!(usize::from(pair.rotation), rotation);
        assert_eq!(pair.candidate.seats[rotation], blueprint.digest());
        assert_eq!(
            pair.candidate.transcript_digest,
            pair.incumbent.transcript_digest
        );
        assert_eq!(pair.candidate.trace, pair.incumbent.trace);
        assert_eq!(pair.candidate.utilities, pair.incumbent.utilities);
        assert_eq!(pair.candidate.utilities.iter().sum::<i64>(), 0);
        assert_eq!(pair.candidate.coverage.len(), pair.incumbent.coverage.len());
        for (left, right) in pair.candidate.coverage.iter().zip(&pair.incumbent.coverage) {
            assert_eq!(left.seat, rotation);
            assert_eq!(right.seat, rotation);
            assert_eq!(left.arm, 0);
            assert_eq!(right.arm, 1);
            assert_eq!(left.categories, right.categories);
            assert_eq!(left.matched_exact_key, right.matched_exact_key);
        }
    }

    // Exercise scheduling and atomic publication, including interrupted writes.
    let later = arena.play_group(1, false).unwrap();
    let records = directory.path().join("groups");
    later.publish(&records).unwrap();
    fs::write(records.join(".interrupted"), b"{").unwrap();
    assert_eq!(GroupRecord::committed_ids(&records).unwrap(), [1]);
    group.publish(&records).unwrap();
    assert!(group.publish(&records).is_err());
    assert_eq!(
        GroupRecord::load_all(&records, HASH).unwrap(),
        [group.clone(), later.clone()]
    );
    assert_eq!(arena.play_group(0, true).unwrap(), group);
    assert_eq!(arena.play_group(1, false).unwrap(), later);
    assert!(GroupRecord::load(&records, &"a".repeat(64), 0).is_err());

    let mut partial = group.clone();
    partial.pairs[1].rotation = 0;
    assert!(partial.publish(&records).is_err());
    let path = GroupRecord::path(&records, 1);
    let mut envelope: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    envelope["checksum"] = serde_json::Value::String("0".repeat(64));
    fs::write(&path, serde_json::to_vec(&envelope).unwrap()).unwrap();
    assert!(GroupRecord::load(&records, HASH, 1).is_err());
    fs::write(&path, b"{").unwrap();
    assert!(GroupRecord::load(&records, HASH, 1).is_err());

    // Identical-policy opponents must not determine focal membership.
    // The explicit three-player layout includes all alternating focal seats.
    let team = arena.with_team().unwrap().play_group(0, true).unwrap();
    assert_eq!(team.focal_count, 3);
    assert_eq!(team.differences(), [0; 6]);
    assert!(GroupUtility::from_record(&team).is_err());
    assert!(GroupUtility::from_team_record(&team).is_ok());
    let mut teammate_recorded = false;
    for (rotation, pair) in team.pairs.iter().enumerate() {
        for entry in pair
            .candidate
            .coverage
            .iter()
            .chain(&pair.incumbent.coverage)
        {
            assert_eq!(entry.seat % 2, rotation % 2);
            teammate_recorded |= entry.seat != rotation;
        }
    }
    assert!(teammate_recorded);
    let mut missing_teammate = team.clone();
    let pair = missing_teammate
        .pairs
        .iter_mut()
        .find(|pair| {
            pair.candidate
                .coverage
                .iter()
                .any(|entry| entry.seat != usize::from(pair.rotation))
        })
        .unwrap();
    let position = pair
        .candidate
        .coverage
        .iter()
        .position(|entry| entry.seat != usize::from(pair.rotation))
        .unwrap();
    pair.candidate.coverage.remove(position);
    assert!(missing_teammate.validate().is_err());
}

#[test]
fn unit_conversion() {
    let groups = [0, 1].map(|group_id| GroupUtility {
        group_id,
        candidate: [2; 6],
        incumbent: [0; 6],
    });
    let analysis = analyze("golden", &groups, BOOTSTRAP_SEED, None).unwrap();
    assert_eq!(analysis.mean_bb_per_hand, 0.02);
    assert_eq!(analysis.mean_bb_per_100, 2.0);
    assert_eq!(analysis.mean_mbb_per_hand, 20.0);
    assert_eq!(analysis.lower_bb_per_hand, 0.02);
    assert_eq!(analysis.upper_bb_per_hand, 0.02);
}

#[test]
fn inconclusive() {
    let groups = [
        GroupUtility {
            group_id: 0,
            candidate: [-1; 6],
            incumbent: [0; 6],
        },
        GroupUtility {
            group_id: 1,
            candidate: [3; 6],
            incumbent: [0; 6],
        },
    ];
    let analysis = analyze("inconclusive", &groups, BOOTSTRAP_SEED, None).unwrap();
    assert!(analysis.mean_bb_per_hand > 0.0);
    assert_eq!(analysis.superiority, Superiority::Inconclusive);
    assert_eq!(classify_superiority(0.005, 0.02), Superiority::Inconclusive);
}

#[test]
fn strategy_stream_isolation() {
    let sample = |study, group, rotation, seat, ordinal| {
        strategy_draw(study, 23003, group, rotation, seat, ordinal)
    };
    let first = sample("held-out", 0, 0, Seat::Btn, 0);
    for draw in [
        sample("pilot", 0, 0, Seat::Btn, 0),
        sample("held-out", 1, 0, Seat::Btn, 0),
        sample("held-out", 0, 1, Seat::Btn, 0),
        sample("held-out", 0, 0, Seat::Bb, 0),
        sample("held-out", 0, 0, Seat::Btn, 1),
    ] {
        assert_ne!(first, draw);
        assert!((0.0..1.0).contains(&draw));
    }
    assert_eq!(first, sample("held-out", 0, 0, Seat::Btn, 0));
}
