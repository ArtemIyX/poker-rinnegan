use std::{collections::BTreeSet, path::Path};

use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
};
use rinnegan_cfr::{
    Action as TinyAction, Deal, Game, InfoKey, InfoRow, Node, Rank, full::FullTreeTrainer,
    sample::choose_weighted,
};
use rinnegan_game::{Action, Seat, Street, ValidatedRules};
use rinnegan_store::ResidentLimits;
use rinnegan_trainer::{
    DecisionKey, RunIdentity, RunLimits, TrainError,
    adapter::reference_rules,
    aggregate::{AggregateMeta, AggregateReader, AggregateRow, append_snapshot, merge_snapshots},
    average::{PF_WALKS, PreflopAverage},
    resident::ResidentRun,
    snapshots::{SnapshotReader, write_snapshot},
};

const AVERAGE_BUDGET: usize = 2 << 30;
const MERGE_BUDGET: usize = 48 << 20;
const DISK_BUDGET: u64 = 128 << 20;

fn fixture(directory: &Path) -> (ValidatedRules, VerifiedArtifact, ResidentRun) {
    let rules = reference_rules().unwrap();
    let model = build_artifact(
        &directory.join("cards/manifest.json"),
        ArtifactSpec {
            seed: 17,
            buckets: [4; 3],
            training_count: 128,
            held_out_count: 32,
            card_budget_bytes: 32 << 20,
        },
    )
    .unwrap();
    let identity = RunIdentity {
        experiment: *blake3::hash(rinnegan_trainer::epoch::R1_CONTRACT.as_bytes()).as_bytes(),
        rules: *rules.fingerprint().as_bytes(),
        menu: *MenuId::SmallV1.digest().as_bytes(),
        artifact: model.identity(),
        seed: 17,
        stop_after_passes: 288,
    };
    let run =
        ResidentRun::new_r1(identity, RunLimits::default(), ResidentLimits::micro_r1()).unwrap();
    (rules, model, run)
}

#[test]
fn own_reach() {
    let game = Game::new(
        2,
        vec![
            InfoRow {
                key: InfoKey {
                    actor: 0,
                    private_rank: Rank::Jack,
                    public_rank: None,
                    history: vec![],
                },
                actions: vec![
                    TinyAction::Check,
                    TinyAction::Bet,
                    TinyAction::Call,
                    TinyAction::Fold,
                ],
            },
            InfoRow {
                key: InfoKey {
                    actor: 0,
                    private_rank: Rank::Jack,
                    public_rank: None,
                    history: vec![TinyAction::Check],
                },
                actions: vec![TinyAction::Fold, TinyAction::Call],
            },
        ],
        vec![
            Node::Terminal([0.0; 3]),
            Node::Decision {
                row: 1,
                children: vec![0, 0],
            },
            Node::Decision {
                row: 0,
                children: vec![1, 0, 0, 0],
            },
        ],
        vec![Deal {
            root: 2,
            probability: 1.0,
            private: [Rank::Jack, Rank::Queen, Rank::Jack],
            public: None,
            physical: [0, 1, u8::MAX],
        }],
    )
    .unwrap();
    let mut oracle = FullTreeTrainer::new(&game);
    let initial = oracle.profile().unwrap();
    oracle.iterate().unwrap();
    let mut numerator = [0.0; 2];
    let mut oracle_numerator = [0.0; 2];
    let mut denominator = 0.0;
    for draw in [0.125, 0.375, 0.625, 0.875] {
        if choose_weighted(initial.row(0), draw).unwrap() == 0 {
            denominator += 0.25;
            for (sum, p) in numerator.iter_mut().zip([0.6, 0.4]) {
                *sum += 0.25 * p;
            }
            for (sum, p) in oracle_numerator.iter_mut().zip(initial.row(1)) {
                *sum += 0.25 * p;
            }
        }
    }
    assert_eq!(oracle.average().denominators()[1], denominator);
    assert_eq!(oracle.average().numerators()[1], oracle_numerator);
    assert_eq!(denominator, 0.25);
    for (actual, expected) in numerator.into_iter().zip([0.15_f64, 0.10]) {
        assert!((actual - expected).abs() <= 1e-10);
    }
}

#[test]
fn late_row() {
    let row = AggregateRow {
        key: DecisionKey {
            street: Street::Flop,
            actor: Seat::ORDER[0],
            bucket: 0,
            path: Vec::new(),
        },
        actions: vec![Action::Check, Action::Call],
        sums: vec![0.8, 0.2],
        present: 1,
    };
    let probabilities = row.probabilities(3).unwrap();
    assert!((probabilities[0] - 0.6).abs() < 1e-15);
    assert!((probabilities[1] - 0.4).abs() < 1e-15);
    assert!(row.probabilities(0).is_err());

    // Exercise the same missing-snapshot rule with real frozen policy streams.
    let directory = tempfile::tempdir().unwrap();
    let (rules, model, mut run) = fixture(directory.path());
    let mut sources = Vec::new();
    let mut prior = None;
    for boundary in 1..=3 {
        run.run_epoch(&rules, &model, 16).unwrap();
        let snapshot = directory.path().join(format!("snapshot-{boundary}"));
        let aggregate = directory.path().join(format!("aggregate-{boundary}"));
        let meta = write_snapshot(&snapshot, &run, DISK_BUDGET, MERGE_BUDGET).unwrap();
        let previous = prior
            .as_ref()
            .map(|(path, meta): &(std::path::PathBuf, AggregateMeta)| (path.as_path(), meta));
        let next = append_snapshot(
            previous,
            &snapshot,
            &meta,
            &aggregate,
            MERGE_BUDGET,
            DISK_BUDGET,
        )
        .unwrap();
        // Recreate provenance through its durable encoding before continuing.
        let restored: AggregateMeta =
            serde_json::from_slice(&serde_json::to_vec(&next).unwrap()).unwrap();
        assert_eq!(restored, next);
        prior = Some((aggregate, restored));
        sources.push((snapshot, meta));
    }

    let (path, meta) = prior.unwrap();
    let clean_path = directory.path().join("clean");
    let clean = merge_snapshots(&sources, &clean_path, MERGE_BUDGET, DISK_BUDGET).unwrap();
    assert_eq!(clean, meta);
    assert_eq!(
        std::fs::read(path.as_path()).unwrap(),
        std::fs::read(clean_path).unwrap()
    );
    assert_eq!(meta.boundaries, [96, 192, 288]);
    let mut last = SnapshotReader::open(&sources[2].0, &sources[2].1, MERGE_BUDGET).unwrap();
    let mut aggregate = AggregateReader::open(path.as_path(), &meta, MERGE_BUDGET).unwrap();
    let mut latest = last.next_row().unwrap();
    let mut late_rows = 0;
    while let Some(row) = aggregate.next_row().unwrap() {
        while latest
            .as_ref()
            .is_some_and(|candidate| candidate.key < row.key)
        {
            latest = last.next_row().unwrap();
        }
        if row.present == 1
            && let Some(candidate) = latest.as_ref().filter(|candidate| candidate.key == row.key)
        {
            late_rows += 1;
            assert_eq!(candidate.probabilities, row.sums);
            let missing = 2.0 / row.actions.len() as f64;
            let expected: Vec<_> = candidate
                .probabilities
                .iter()
                .map(|p| (p + missing) / 3.0)
                .collect();
            assert_eq!(row.probabilities(3).unwrap(), expected);
        }
    }
    assert!(late_rows > 0);
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "full sweep runs in the release acceptance suite"
)]
fn balanced_sweep() {
    let directory = tempfile::tempdir().unwrap();
    let (rules, model, mut run) = fixture(directory.path());
    run.run_epoch(&rules, &model, 16).unwrap();
    let training_digest = run.logical_digest().unwrap();
    let initial = PreflopAverage::default();
    let mut walks = BTreeSet::new();
    let (clean, clean_report) = initial
        .stage_sweep(&run, AVERAGE_BUDGET, |seat, class| {
            assert!(walks.insert((seat.index(), class)));
            Ok(())
        })
        .unwrap();
    assert_eq!(clean_report.walks, PF_WALKS);
    assert_eq!(walks.len(), PF_WALKS);
    let mut clean_hash = blake3::Hasher::new();
    clean.write(&mut clean_hash).unwrap();
    let clean_digest = clean_hash.finalize();
    drop(clean);

    // Cancel only the final walk after staging all preceding contributions.
    let mut attempted = 0;
    let cancelled = initial.stage_sweep(&run, AVERAGE_BUDGET, |_, _| {
        attempted += 1;
        if attempted == PF_WALKS {
            Err(TrainError::Invalid("injected final walk failure"))
        } else {
            Ok(())
        }
    });
    assert!(matches!(
        cancelled,
        Err(TrainError::Invalid("injected final walk failure"))
    ));
    assert_eq!(attempted, PF_WALKS);
    assert_eq!(initial.completed_sweeps(), 0);
    assert!(initial.rows().is_empty());

    let (retry, retry_report) = initial
        .stage_sweep(&run, AVERAGE_BUDGET, |_, _| Ok(()))
        .unwrap();
    assert_eq!(retry_report.walks, PF_WALKS);
    assert_eq!(retry.completed_sweeps(), 1);
    let mut retry_hash = blake3::Hasher::new();
    retry.write(&mut retry_hash).unwrap();
    assert_eq!(clean_digest, retry_hash.finalize());
    assert_eq!(training_digest, run.logical_digest().unwrap());
    println!(
        "full sweep: {} rows, {} bytes peak, {} ns wall",
        retry_report.retained_rows, retry_report.peak_bytes, retry_report.wall_nanos
    );
}
