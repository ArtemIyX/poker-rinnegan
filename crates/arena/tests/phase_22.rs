//! Phase 22 synthetic correctness fixtures. Empirical coverage is independent.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
};
use rinnegan_arena::{
    codec::{
        Blueprint, EncodedProbabilities, Encoding, ReaderLimits, TV_TOLERANCE, normalize_f32,
        quantize_f32, quantize_integer, total_variation,
    },
    export::{ExportOptions, export},
    lookup::{LookupError, VisibleQuery, generate_corpus, play_detached, report_coverage},
};
use rinnegan_cards::deal;
use rinnegan_game::{
    Action, Chips, HandContext, PublicEvent, PublicState, Street, ValidatedRules, apply,
};
use rinnegan_store::policy::{
    AVERAGED_CONTRACT, AVERAGED_MAGIC, AveragePolicyMode, AveragePolicyProvenance, DecisionKey,
    LookupCategory, RunIdentity, reference_rules, write_actions, write_identity, write_key,
};

const RULES: &str = r#"schema = 1
id = "sixmax-v1"
seats = ["BTN", "SB", "BB", "UTG", "HJ", "CO"]
stack_chips = 10000
small_blind = 50
big_blind = 100
ante = 0
rake = 0
"#;

struct Fixture {
    directory: tempfile::TempDir,
    rules: ValidatedRules,
    model: VerifiedArtifact,
    source: PathBuf,
    known: VisibleQuery,
    undefined: VisibleQuery,
    absent: VisibleQuery,
    new_history: VisibleQuery,
}

impl Fixture {
    fn new() -> Self {
        Self::with_descendant(false)
    }

    fn with_descendant(descendant: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let rules = reference_rules().unwrap();
        fs::write(directory.path().join("rules.toml"), RULES).unwrap();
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
        // Obtain three independently dealt distinct root buckets.
        let corpus = generate_corpus(&rules, 1722, 16).unwrap();
        let mut roots = Vec::new();
        let mut buckets = Vec::new();
        for query in &corpus {
            if query.history.is_empty() {
                let (_, _, cards) = query.replay(&rules, 244).unwrap();
                let bucket = model.assign(&cards).unwrap().bucket;
                if !buckets.contains(&bucket) {
                    buckets.push(bucket);
                    roots.push(query.clone());
                }
            }
        }
        let known = roots[0].clone();
        let undefined = roots[1].clone();
        let absent = roots[2].clone();
        let new_history = corpus[1].clone();
        let source = directory.path().join("source.policy");
        // Construct a sealed averaged-policy fixture using the legacy format.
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
        let row_count = 2 + u64::from(descendant);
        for count in [row_count, row_count, 0, 0, 0] {
            bytes.extend_from_slice(&count.to_le_bytes());
        }
        let mut rows = [(buckets[0], false), (buckets[1], true)];
        rows.sort_unstable();
        let (state, path, _) = known.replay(&rules, 244).unwrap();
        let menu = MenuId::SmallV1.generate(&state, known.actor).unwrap();
        let width = menu.actions().len();
        for (bucket, undefined) in rows {
            write_key(
                &mut bytes,
                &DecisionKey {
                    path: path.clone(),
                    street: Street::Preflop,
                    actor: known.actor,
                    bucket,
                },
            )
            .unwrap();
            write_actions(&mut bytes, menu.actions()).unwrap();
            for index in 0..width {
                let probability = if undefined {
                    1.0_f32 / width as f32
                } else if index == 1 {
                    1.0
                } else {
                    0.0
                };
                bytes.extend_from_slice(&probability.to_bits().to_le_bytes());
            }
            bytes.push(u8::from(undefined));
        }
        if descendant {
            let query = &corpus[2];
            let (state, path, input) = query.replay(&rules, 244).unwrap();
            let menu = MenuId::SmallV1.generate(&state, query.actor).unwrap();
            write_key(
                &mut bytes,
                &DecisionKey {
                    path,
                    street: query.street,
                    actor: query.actor,
                    bucket: model.assign(&input).unwrap().bucket,
                },
            )
            .unwrap();
            write_actions(&mut bytes, menu.actions()).unwrap();
            for index in 0..menu.actions().len() {
                bytes.extend_from_slice(
                    &(if index == 0 { 1.0_f32 } else { 0.0 })
                        .to_bits()
                        .to_le_bytes(),
                );
            }
            bytes.push(0);
        }
        let checksum = blake3::hash(&bytes);
        bytes.extend_from_slice(checksum.as_bytes());
        fs::write(&source, &bytes).unwrap();
        Self {
            directory,
            rules,
            model,
            source,
            known,
            undefined,
            absent,
            new_history,
        }
    }

    fn export(&self, path: &Path) {
        export(
            &self.source,
            path,
            &ExportOptions {
                limits: ReaderLimits::default(),
                buckets: [4; 3],
                variant: "R1".into(),
                variant_fingerprint:
                    "ad27c3452e2b0922151124ff1810a5f95ab133240cbf910d6d69bf6bb18c1eaf".into(),
                generation: "synthetic-96".into(),
                encoding: Encoding::F32,
                expected_source_digest: None,
                buffer_bytes: 65536,
            },
        )
        .unwrap();
    }
}

#[test]
fn miss_decomposition() {
    use rinnegan_arena::coverage_progression::{Counts, PrefixAudit, diagnose};
    let fixture = Fixture::with_descendant(true);
    let path = fixture.directory.path().join("blueprint");
    fixture.export(&path);
    let blueprint = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let corpus = generate_corpus(&fixture.rules, 1722, 1).unwrap();
    let queries = [
        &fixture.known,
        &fixture.undefined,
        &fixture.absent,
        &fixture.new_history,
        &corpus[3],
    ];
    let mut counts = Counts::default();
    let mut audit = PrefixAudit::default();
    for (index, query) in queries.into_iter().enumerate() {
        let (classification, key) = diagnose(
            &blueprint,
            &fixture.rules,
            &fixture.model,
            query,
            index,
            None,
            None,
        )
        .unwrap();
        if index == 3 {
            assert!(classification.missing_decision);
            assert_eq!(classification.first_missing_edge, None);
        }
        if index == 4 {
            assert!(!classification.missing_decision);
            assert_eq!(classification.first_missing_edge, Some(2));
        }
        counts.record(&classification).unwrap();
        audit.record(key, &classification);
    }
    assert_eq!(audit.validate(&blueprint).unwrap(), 5);
    assert_eq!(counts.attempts, 5);
    assert_eq!(counts.exact, 1);
    assert_eq!(counts.undefined_average, 1);
    assert_eq!(counts.unseen_bucket, 1);
    assert_eq!(counts.missing_decision, 1);
    assert_eq!(counts.missing_edge, 1);
    assert_eq!(counts.rates().exact, Some(0.25));
    assert_eq!(counts.rates().history, Some(0.5));
    assert_eq!(counts.rates().conditional_bucket, Some(0.5));
    assert_eq!(counts.rates().fallback_exposure, Some(0.8));
    assert_eq!(Counts::default().rates().exact, None);
    assert_eq!(Counts::default().rates().history, None);
    assert_eq!(Counts::default().rates().conditional_bucket, None);
}

#[test]
fn occupancy_exact_attribution() {
    use rinnegan_arena::{
        branch_occupancy::{audit, decode_path, diagnose, path_hex},
        coverage_progression::{CorpusStratum, Counts},
        probes::PotCategory,
    };

    let fixture = Fixture::with_descendant(true);
    let path = fixture.directory.path().join("blueprint");
    fixture.export(&path);
    let blueprint = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let corpus = generate_corpus(&fixture.rules, 1722, 1).unwrap();
    let queries = [
        &fixture.known,
        &fixture.undefined,
        &fixture.absent,
        &fixture.new_history,
        &corpus[3],
        corpus
            .iter()
            .find(|query| query.street == Street::River)
            .unwrap(),
    ];
    let mut counts = Counts::default();
    let samples: Vec<_> = queries
        .iter()
        .enumerate()
        .map(|(index, query)| {
            let receipt = diagnose(
                &blueprint,
                &fixture.rules,
                &fixture.model,
                query,
                index,
                CorpusStratum::PassiveCheckDown,
                PotCategory::Limped,
            )
            .unwrap();
            counts.record(&receipt.classification).unwrap();
            let path = &receipt.key.as_ref().unwrap().path;
            assert_eq!(
                decode_path(receipt.path_hex.as_ref().unwrap()).unwrap(),
                *path
            );
            receipt
        })
        .collect();
    assert_eq!(samples[0].path_hex.as_deref(), Some(""));
    assert!(samples[3].classification.missing_decision);
    let branch = samples[4].branch.as_ref().unwrap();
    assert_eq!(samples[4].classification.first_missing_edge, Some(2));
    assert_eq!(branch.depth, 3);
    assert_eq!(branch.street, 0);
    assert_eq!(
        branch.path_hex,
        samples[5].branch.as_ref().unwrap().path_hex
    );
    assert_eq!(samples[5].classification.street, 3);
    assert!(samples[5].path_hex.as_ref().unwrap().contains("0103"));
    let witness = branch.parent_witness.as_ref().unwrap();
    assert_eq!(witness.path.len(), 2);
    assert!(
        blueprint
            .contains_prefix(&decode_path(&branch.path_hex).unwrap()[..2])
            .unwrap()
    );
    assert!(
        !blueprint
            .contains_prefix(&decode_path(&branch.path_hex).unwrap())
            .unwrap()
    );
    assert_eq!(counts.attempts, 6);
    assert_eq!(counts.exact, 1);
    assert_eq!(counts.undefined_average, 1);
    assert_eq!(counts.unseen_bucket, 1);
    assert_eq!(counts.missing_decision, 1);
    assert_eq!(counts.missing_edge, 2);
    let report = audit(&blueprint, &samples).unwrap();
    assert_eq!(report.sample_count, 6);
    assert_eq!(report.scanned_rows, 3);
    assert_eq!(report.witnesses[4].matched_depth, 2);
    assert_eq!(
        report.witnesses[5].absent_child,
        Some(branch.path_hex.clone())
    );

    // A forged branch key cannot pass simply by copying the semantic digest.
    let mut colliding = samples.clone();
    colliding[4].branch.as_mut().unwrap().path_hex = "000000000000".into();
    assert!(audit(&blueprint, &colliding).is_err());
    assert_eq!(
        path_hex(&decode_path("0001010101020103").unwrap()),
        "0001010101020103"
    );
    assert!(decode_path("0005").is_err());
    assert!(decode_path("000").is_err());
}

#[test]
fn occupancy_parity() {
    use rinnegan_arena::{
        IndexLayout, ReaderOptions,
        branch_occupancy::{audit, diagnose},
        coverage_progression::CorpusStratum,
        probes::PotCategory,
    };

    let fixture = Fixture::with_descendant(true);
    let path = fixture.directory.path().join("compact-parity");
    fixture.export(&path);
    let corpus = generate_corpus(&fixture.rules, 1722, 1).unwrap();
    let queries = [
        &fixture.known,
        &fixture.undefined,
        &fixture.absent,
        &fixture.new_history,
        &corpus[3],
        corpus
            .iter()
            .find(|query| query.street == Street::River)
            .unwrap(),
    ];
    let receipts = |blueprint: &Blueprint| {
        queries
            .iter()
            .enumerate()
            .map(|(index, query)| {
                diagnose(
                    blueprint,
                    &fixture.rules,
                    &fixture.model,
                    query,
                    index,
                    CorpusStratum::PassiveCheckDown,
                    PotCategory::Limped,
                )
                .unwrap()
            })
            .collect::<Vec<_>>()
    };
    let legacy = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let expected = receipts(&legacy);
    let expected_audit = serde_json::to_value(audit(&legacy, &expected).unwrap()).unwrap();
    for layout in [
        IndexLayout::SharedChecksum,
        IndexLayout::Relative32,
        IndexLayout::Relative16,
    ] {
        for block_rows in [64, 256] {
            for cache_mib in [0, 4, 16] {
                let reader = Blueprint::open_with_options(
                    &path,
                    ReaderLimits::default(),
                    ReaderOptions {
                        layout,
                        block_rows,
                        cache_mib,
                    },
                )
                .unwrap();
                let actual = receipts(&reader);
                assert_eq!(actual, expected);
                assert_eq!(
                    serde_json::to_value(audit(&reader, &actual).unwrap()).unwrap(),
                    expected_audit
                );
                for query in &queries {
                    assert_eq!(
                        reader
                            .lookup(query, &fixture.rules, &fixture.model)
                            .unwrap(),
                        legacy
                            .lookup(query, &fixture.rules, &fixture.model)
                            .unwrap()
                    );
                }
            }
        }
    }
}

#[test]
fn occupancy_root_and_holdout_streams() {
    use rinnegan_arena::{
        branch_occupancy::{Batch, audit, diagnose},
        coverage_progression::{CorpusStratum, supplemental_hand},
        probes::PotCategory,
    };
    let fixture = Fixture::new();
    let path = fixture.directory.path().join("blueprint");
    fixture.export(&path);
    let blueprint = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let receipt = diagnose(
        &blueprint,
        &fixture.rules,
        &fixture.model,
        &fixture.new_history,
        0,
        CorpusStratum::Limped,
        PotCategory::Limped,
    )
    .unwrap();
    assert_eq!(receipt.classification.first_missing_edge, Some(0));
    let branch = receipt.branch.as_ref().unwrap();
    assert_eq!(branch.depth, 1);
    assert!(branch.parent_witness.is_none());
    assert_eq!(
        audit(&blueprint, &[receipt]).unwrap().witnesses[0].matched_depth,
        0
    );
    for stratum in CorpusStratum::ALL {
        let discovery = Batch::Discovery.hand(&fixture.rules, stratum, 0).unwrap();
        assert_eq!(
            discovery,
            supplemental_hand(&fixture.rules, stratum, 0).unwrap()
        );
        let first = Batch::Holdout1.hand(&fixture.rules, stratum, 0).unwrap();
        let second = Batch::Holdout2.hand(&fixture.rules, stratum, 0).unwrap();
        assert_ne!(first, second);
        assert_ne!(discovery, first);
        assert_eq!(
            first,
            Batch::Holdout1.hand(&fixture.rules, stratum, 0).unwrap()
        );
        assert!(Batch::Holdout1.hand(&fixture.rules, stratum, 256).is_err());
    }
}

#[test]
fn coverage_replay() {
    use rinnegan_arena::coverage_progression::{
        CorpusStratum, Counts, diagnose, supplemental_hand,
    };
    let fixture = Fixture::new();
    let path = fixture.directory.path().join("blueprint");
    fixture.export(&path);
    let blueprint = Blueprint::open(&path, ReaderLimits::default()).unwrap();
    let mut queries = generate_corpus(&fixture.rules, 1722, 8).unwrap();
    queries.extend(rinnegan_arena::probes::diagnostic_hand(&fixture.rules, 0).unwrap());
    let original = report_coverage(&blueprint, &fixture.rules, &fixture.model, &queries).unwrap();
    let mut counts = Counts::default();
    for (index, query) in queries.iter().enumerate() {
        let (classification, _) = diagnose(
            &blueprint,
            &fixture.rules,
            &fixture.model,
            query,
            index,
            None,
            None,
        )
        .unwrap();
        counts.record(&classification).unwrap();
    }
    assert_eq!(counts.attempts as usize, original.total.attempts);
    assert_eq!(counts.exact as usize, original.total.exact);
    assert_eq!(
        counts.undefined_average as usize,
        original.total.undefined_average
    );
    assert_eq!(counts.unseen_bucket as usize, original.total.unseen_bucket);
    assert_eq!(
        (counts.missing_edge + counts.missing_decision) as usize,
        original.total.unseen_history
    );
    assert_eq!(counts.rates().exact, original.total.coverage);

    for stratum in CorpusStratum::ALL {
        let first = supplemental_hand(&fixture.rules, stratum, 0).unwrap();
        let same = supplemental_hand(&fixture.rules, stratum, 0).unwrap();
        assert_eq!(first, same);
        assert!(matches!(
            first.terminal_history.last().unwrap(),
            PublicEvent::Settlement { .. }
        ));
        let raises = first.terminal_history.iter().filter(|event| matches!(event,
            PublicEvent::Action(action) if action.street == Street::Preflop && matches!(action.action, Action::RaiseTo(_))
        )).count();
        assert_eq!(
            raises,
            match stratum {
                CorpusStratum::SingleRaised => 1,
                CorpusStratum::MultiRaised => 2,
                _ => 0,
            }
        );
        if stratum == CorpusStratum::PassiveCheckDown {
            assert_eq!(first.queries.len(), 24);
            assert!(first.terminal_history.iter().all(|event| match event {
                PublicEvent::Action(action) =>
                    matches!(action.action, Action::Call | Action::Check),
                _ => true,
            }));
        }
    }
}

#[test]
fn paired_transitions() {
    use rinnegan_arena::coverage_progression::{Binding, diagnose, transitions};
    use std::io::Write;
    let before = Fixture::new();
    let after = Fixture::with_descendant(true);
    let first = before.directory.path().join("blueprint");
    let second = after.directory.path().join("blueprint");
    before.export(&first);
    after.export(&second);
    let first = Blueprint::open(&first, ReaderLimits::default()).unwrap();
    let second = Blueprint::open(&second, ReaderLimits::default()).unwrap();
    let queries = generate_corpus(&before.rules, 1722, 1).unwrap();
    let receipt = |blueprint: &Blueprint| {
        let mut bytes = serde_json::to_vec(&Binding::new(blueprint)).unwrap();
        writeln!(bytes).unwrap();
        for (index, query) in [&queries[2], &queries[2], &before.known, &before.absent]
            .into_iter()
            .enumerate()
        {
            let (classification, _) = diagnose(
                blueprint,
                &before.rules,
                &before.model,
                query,
                index,
                None,
                None,
            )
            .unwrap();
            serde_json::to_writer(&mut bytes, &classification).unwrap();
            writeln!(bytes).unwrap();
        }
        bytes
    };
    let a = receipt(&first);
    let b = receipt(&second);
    let gains = transitions(&a[..], &b[..]).unwrap();
    assert_eq!(gains.matched, 4);
    assert_eq!(gains.gained, 2);
    assert_eq!(gains.distinct_new_exact, [1, 0, 0, 0]);
    assert_eq!(gains.lost, 0);
    assert_eq!(gains.exact_both, 1);
    assert_eq!(gains.nonexact_both, 1);
    let losses = transitions(&b[..], &a[..]).unwrap();
    assert_eq!(losses.lost, 2);
    assert_eq!(losses.distinct_lost_exact, [1, 0, 0, 0]);
    assert!(transitions(&a[..], &b[..b.len() - 1]).is_err());
}

#[test]
fn support() {
    assert_eq!(quantize_integer(&[5, 3, 2]).unwrap(), vec![128, 76, 51]);
    assert_eq!(quantize_integer(&[1, 1]).unwrap(), vec![128, 127]);
    assert_eq!(quantize_f32(&[1.0]).unwrap(), vec![255]);
    let input = [1.0, f32::MIN_POSITIVE, 0.0];
    let encoded = quantize_f32(&input).unwrap();
    assert_eq!(encoded, [255, 0, 0]);
    assert_eq!(
        encoded.iter().map(|&value| u32::from(value)).sum::<u32>(),
        255
    );
    let normalized = normalize_f32(&input).unwrap();
    let decoded = EncodedProbabilities::U8(encoded).decode().unwrap();
    assert!(normalized[1] > 0.0 && decoded[1] == 0.0);
    assert!(total_variation(&normalized, &decoded) <= input.len() as f64 / 510.0 + TV_TOLERANCE);
    assert!(quantize_f32(&[f32::NAN]).is_err());
    assert!(quantize_integer(&[0, 0]).is_err());
}

#[test]
fn coverage() {
    let fixture = Fixture::new();
    let path = fixture.directory.path().join("blueprint");
    fixture.export(&path);
    let blueprint = Blueprint::open(&path, ReaderLimits::default()).unwrap();

    for (query, expected) in [
        (&fixture.known, LookupCategory::Exact),
        (&fixture.undefined, LookupCategory::UndefinedAverage),
        (&fixture.absent, LookupCategory::UnseenBucket),
        (&fixture.new_history, LookupCategory::UnseenHistory),
    ] {
        let result = blueprint
            .lookup(query, &fixture.rules, &fixture.model)
            .unwrap();
        assert_eq!(result.category, expected);
        assert!((result.probabilities.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
        if expected != LookupCategory::Exact {
            assert!(
                result
                    .probabilities
                    .iter()
                    .all(|p| *p == 1.0 / result.actions.len() as f64)
            );
        }
    }

    // Legal raise-to 201 at genesis is between minimum and first menu size.
    let context = HandContext::new("off-tree fixture", deal(17, 0)).unwrap();
    let genesis = PublicState::with_context(&fixture.rules, &context).unwrap();
    let actor = genesis.snapshot().phase.actor().unwrap();
    let off_tree = Action::RaiseTo(Chips::new(201));
    let state = apply(&genesis, actor, off_tree).unwrap();
    let query = VisibleQuery::from_hand(&state, &context).unwrap();
    assert!(
        matches!(blueprint.lookup(&query, &fixture.rules, &fixture.model), Err(LookupError::OffTree(action)) if action == off_tree)
    );
    let mut invalid = query.clone();
    if let PublicEvent::Action(action) = &mut invalid.history[0] {
        action.transfer = Chips::ZERO;
    }
    assert!(matches!(
        blueprint.lookup(&invalid, &fixture.rules, &fixture.model),
        Err(LookupError::Invalid(_))
    ));
    invalid = fixture.known.clone();
    invalid.hole_cards[1] = invalid.hole_cards[0];
    assert!(matches!(
        blueprint.lookup(&invalid, &fixture.rules, &fixture.model),
        Err(LookupError::Card(_))
    ));

    let river = generate_corpus(&fixture.rules, 1722, 1)
        .unwrap()
        .into_iter()
        .find(|query| query.street == Street::River)
        .unwrap();
    let result = blueprint
        .lookup(&river, &fixture.rules, &fixture.model)
        .unwrap();
    assert_eq!(result.category, LookupCategory::UnseenHistory);
    assert_eq!(result.street_policy_id, "current-v1");
    let mut wrong_board = river.clone();
    wrong_board.board.swap(0, 1);
    assert!(matches!(
        blueprint.lookup(&wrong_board, &fixture.rules, &fixture.model),
        Err(LookupError::Invalid(_))
    ));
    let mut wrong_actor = river;
    wrong_actor.actor = rinnegan_game::Seat::Utg;
    assert!(matches!(
        blueprint.lookup(&wrong_actor, &fixture.rules, &fixture.model),
        Err(LookupError::Invalid(_))
    ));

    let report = report_coverage(
        &blueprint,
        &fixture.rules,
        &fixture.model,
        &[
            fixture.known,
            fixture.undefined,
            fixture.absent,
            fixture.new_history,
            query,
            invalid,
        ],
    )
    .unwrap();
    assert_eq!(report.total.attempts, 6);
    assert_eq!(report.total.eligible, 3);
    assert_eq!(report.total.coverage, Some(1.0 / 3.0));
    assert_eq!(report.total.undefined_average, 1);
    assert_eq!(report.total.off_tree, 1);
    assert_eq!(report.total.invalid, 1);
}

#[test]
fn detached() {
    let fixture = Fixture::new();
    let first = fixture.directory.path().join("first.blueprint");
    let second = fixture.directory.path().join("second.blueprint");
    fixture.export(&first);
    fixture.export(&second);
    assert_eq!(fs::read(&first).unwrap(), fs::read(&second).unwrap());
    // Drop the only source policy before launching the independent executable.
    fs::remove_file(&fixture.source).unwrap();
    let blueprint = Blueprint::open(&first, ReaderLimits::default()).unwrap();
    let expected = play_detached(&blueprint, &fixture.rules, &fixture.model, 17).unwrap();
    assert_eq!(
        expected
            .settlement
            .final_stacks
            .iter()
            .map(|c| c.get())
            .sum::<u64>(),
        60_000
    );
    assert_eq!(expected.settlement.utilities.iter().sum::<i64>(), 0);
    let run = || {
        let output = Command::new(env!("CARGO_BIN_EXE_rinnegan-arena"))
            .current_dir(fixture.directory.path())
            .args([
                "detached",
                "--blueprint",
                "first.blueprint",
                "--rules",
                "rules.toml",
                "--model",
                "model.json",
                "--seed",
                "17",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    let first_run = run();
    assert_eq!(first_run, run());
    let actual: serde_json::Value = serde_json::from_slice(&first_run).unwrap();
    assert_eq!(actual, serde_json::to_value(expected).unwrap());
}
