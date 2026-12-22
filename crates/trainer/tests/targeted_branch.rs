use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
    cache::AssignmentCache,
};
use rinnegan_cfr::sample::choose_weighted;
use rinnegan_trainer::{
    PathEdge, RunIdentity, RunLimits, SerialRun, adapter,
    digest::logical_digest,
    targeted::{GRID, TargetTrie, Targeting, baseline_tickets, proposal},
};
use serde_json::json;
use std::sync::OnceLock;

#[path = "targeted_branch/pilot.rs"]
mod pilot;
#[path = "targeted_branch/recovery.rs"]
mod recovery;
#[path = "targeted_branch/trigger.rs"]
mod trigger;

fn model() -> &'static VerifiedArtifact {
    static MODEL: OnceLock<VerifiedArtifact> = OnceLock::new();
    MODEL.get_or_init(|| {
        let directory = tempfile::tempdir().unwrap();
        build_artifact(
            &directory.path().join("manifest.json"),
            ArtifactSpec {
                seed: 17,
                buckets: [4; 3],
                training_count: 128,
                held_out_count: 32,
                card_budget_bytes: 8 << 20,
            },
        )
        .unwrap()
    })
}

fn serial() -> SerialRun {
    let rules = adapter::reference_rules().unwrap();
    SerialRun::new(
        RunIdentity {
            experiment: [19; 32],
            rules: *rules.fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            artifact: model().identity(),
            seed: 17,
            stop_after_passes: 120,
        },
        RunLimits::default(),
    )
    .unwrap()
}

#[test]
fn proposal_support() {
    for (policy, selected_mask) in [
        (vec![0.5, 0.5, 0.0], 1),
        (vec![1.0 / 3.0; 3], 5),
        (vec![f64::EPSILON / 4.0, 0.5, 0.5], 1),
        (vec![0.1, 0.2, 0.7], 3),
        (vec![0.0, 0.25, 0.75, 0.0], 6),
    ] {
        let baseline = baseline_tickets(&policy).unwrap();
        let q = proposal(&policy, selected_mask).unwrap().unwrap();
        assert_eq!(baseline, q.baseline);
        assert_eq!(baseline.iter().sum::<u64>(), GRID);
        assert_eq!(q.tickets.iter().sum::<u64>(), GRID);
        let mut start = 0;
        for (i, &tickets) in baseline.iter().enumerate() {
            if tickets == 0 {
                assert_eq!(q.tickets[i], 0);
                continue;
            }
            assert!(q.ratio(i).unwrap() <= 1.25);
            for unit in [start, start + tickets - 1] {
                assert_eq!(
                    choose_weighted(&policy, unit as f64 / GRID as f64).unwrap(),
                    i
                );
            }
            start += tickets;
        }
        let probabilities: Vec<_> = (0..policy.len()).map(|i| q.probability(i)).collect();
        start = 0;
        for (i, &tickets) in q.tickets.iter().enumerate() {
            if tickets > 0 {
                for unit in [start, start + tickets - 1] {
                    assert_eq!(
                        choose_weighted(&probabilities, unit as f64 / GRID as f64).unwrap(),
                        i
                    );
                }
            }
            start += tickets;
        }
        println!(
            "M19_PROPOSAL {}",
            json!({"policy":policy,"selected_mask":selected_mask,"baseline":baseline,"proposal":q.tickets})
        );
    }
    assert!(proposal(&[1., 0.], 2).unwrap().is_none());
    assert!(proposal(&[f64::NAN, 1.], 1).is_err());
    // Positive nominal mass completely absorbed by a preceding rounded CDF.
    assert_eq!(
        baseline_tickets(&[0.5, f64::EPSILON / 16.0, 0.5]).unwrap()[1],
        0
    );
}

#[derive(Clone, Copy)]
enum Weighting {
    Correct,
    MissingPrefix,
    MissingSuffix,
    Double,
    SiblingLeakage,
    ProposalForMatching,
}

// Enumerate root choice and downstream choice including a forced edge, an
// absent target row on the root's unvisited branch and zero-support opponent
// action. Each outcome is weighted by its actual proposal grid probability.
fn expectation(weighting: Weighting, treatment: bool) -> [f64; 4] {
    let q1 = proposal(&[0.5, 0.5], 1).unwrap().unwrap();
    let q2 = proposal(&[0.5, 0.5, 0.0], 1).unwrap().unwrap();
    let mut output = [0.; 4];
    for root in 0..2 {
        let root_mass = if treatment { q1.probability(root) } else { 0.5 };
        if root == 1 {
            continue;
        }
        let w = if treatment {
            q1.ratio(root).unwrap()
        } else {
            1.
        };
        for (suffix, utility) in [4.0, 0.0].into_iter().enumerate() {
            let suffix_mass = if treatment {
                q2.probability(suffix)
            } else {
                0.5
            };
            let v = if treatment {
                q2.ratio(suffix).unwrap()
            } else {
                1.
            };
            let mass = root_mass * suffix_mass;
            let a = if matches!(weighting, Weighting::MissingSuffix) {
                utility
            } else {
                v * utility
            };
            let matching = if matches!(weighting, Weighting::ProposalForMatching) {
                0.4
            } else {
                0.25
            };
            let b_value = matching * 2.0 + (1.0 - matching) * 6.0;
            let a_value = matching * a + (1.0 - matching) * b_value;
            let prefix = match weighting {
                Weighting::MissingPrefix => 1.0,
                Weighting::Double => w * w,
                Weighting::SiblingLeakage => w * v,
                _ => w,
            };
            for (dest, delta) in output.iter_mut().zip([
                a - a_value,
                b_value - a_value,
                2.0 - b_value,
                6.0 - b_value,
            ]) {
                *dest += mass * prefix * delta;
            }
        }
    }
    output
}

#[test]
fn weighted_oracle() {
    // Direct exact rational answer: root reach 1/2; downstream baseline
    // value 2 and target B value 5; target A value 17/4.
    let oracle = [-9.0 / 8.0, 3.0 / 8.0, -3.0 / 2.0, 1.0 / 2.0];
    let baseline = expectation(Weighting::Correct, false);
    let corrected = expectation(Weighting::Correct, true);
    for actual in [baseline, corrected] {
        assert!(
            actual
                .iter()
                .zip(oracle)
                .all(|(a, b)| (a - b).abs() <= 1e-10)
        );
    }
    let controls = [
        ("omitted_upstream", Weighting::MissingPrefix),
        ("omitted_downstream", Weighting::MissingSuffix),
        ("double_weight", Weighting::Double),
        ("sibling_leakage", Weighting::SiblingLeakage),
        (
            "proposal_for_regret_matching",
            Weighting::ProposalForMatching,
        ),
    ];
    let negative_controls: Vec<_> = controls
        .into_iter()
        .map(|(name, variant)| {
            let actual = expectation(variant, true);
            assert!(
                actual
                    .iter()
                    .zip(oracle)
                    .any(|(a, b)| (a - b).abs() > 1e-10)
            );
            json!({"name":name, "values":actual})
        })
        .collect();
    println!(
        "M19_ORACLE {}",
        json!({"baseline":baseline,"corrected":corrected,"negative_controls":negative_controls})
    );
}

#[test]
fn r1_noop() {
    let rules = adapter::reference_rules().unwrap();
    let mut plain = serial();
    let mut observed = plain.clone();
    let mut cache = AssignmentCache::new(0).unwrap();
    let targeting = Targeting {
        trie: TargetTrie::new(vec![vec![PathEdge::ActionOrdinal(1)]]).unwrap(),
        treatment: false,
    };
    for _ in 0..6 {
        let a = plain.run_pass(&rules, model(), &mut cache, false).unwrap();
        let b = observed
            .run_targeted_pass(&rules, model(), &mut cache, false, &targeting)
            .unwrap();
        assert_eq!(a.trace_digest, b.trace_digest);
        assert_eq!(a.counters, b.counters);
        b.targeted.unwrap().validate(&targeting).unwrap();
    }
    assert_eq!(
        logical_digest(&plain).unwrap(),
        logical_digest(&observed).unwrap()
    );
    // Make the legal selected root action have zero effective support while
    // retaining a valid row count and layout in the trained reference state.
    let context = rinnegan_game::HandContext::new("no-match", plain.next_deal()).unwrap();
    let root = rinnegan_game::PublicState::with_context(&rules, &context).unwrap();
    let actor = root.snapshot().phase.actor().unwrap();
    assert_ne!(
        actor,
        rinnegan_game::Seat::ORDER[(plain.next_pass % 6) as usize]
    );
    let key = adapter::decision_key(&root, &context, actor, &[], model(), &mut cache).unwrap();
    if !plain.rows.contains_key(&key) {
        let prior = plain
            .rows
            .keys()
            .find(|k| k.path.is_empty() && k.actor == actor)
            .unwrap()
            .clone();
        let row = plain.rows.remove(&prior).unwrap();
        plain.rows.insert(key.clone(), row);
    }
    let row = plain.rows.get_mut(&key).unwrap();
    row.regrets.fill(0.0);
    row.regrets[0] = 1.0;
    let mut no_match = plain.clone();
    let nonmatch = Targeting {
        trie: targeting.trie.clone(),
        treatment: true,
    };
    let a = plain.run_pass(&rules, model(), &mut cache, false).unwrap();
    let b = no_match
        .run_targeted_pass(&rules, model(), &mut cache, false, &nonmatch)
        .unwrap();
    assert_eq!(a.trace_digest, b.trace_digest);
    assert!(b.targeted.unwrap().traces.is_empty());
    assert_eq!(
        logical_digest(&plain).unwrap(),
        logical_digest(&no_match).unwrap()
    );
}

#[test]
fn sibling_isolation() {
    let rules = adapter::reference_rules().unwrap();
    let mut run = serial();
    let mut cache = AssignmentCache::new(0).unwrap();
    let targets = Targeting {
        trie: TargetTrie::new(vec![
            vec![PathEdge::ActionOrdinal(1)],
            vec![PathEdge::ActionOrdinal(1), PathEdge::ActionOrdinal(1)],
        ])
        .unwrap(),
        treatment: true,
    };
    let mut sampled = 0;
    for _ in 0..6 {
        let report = run
            .run_targeted_pass(&rules, model(), &mut cache, false, &targets)
            .unwrap();
        let telemetry = report.targeted.unwrap();
        telemetry.validate(&targets).unwrap();
        sampled += telemetry.traces.len();
        // Trie leaves reached under a correction keep that weight. A new
        // traverser sibling has its own trie node and independently tracked depth.
        assert!(telemetry.traces.iter().all(|e| e.depth <= 2));
    }
    assert!(sampled > 0);
    assert!(!run.rows.is_empty());
}
