use rinnegan_abstraction::{
    MenuId,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
    cache::AssignmentCache,
};
use rinnegan_cfr::sample::choose_weighted;
use rinnegan_trainer::{DecisionKey, Row, serial::TraceEvent};
use rinnegan_trainer::{
    PathEdge, RunIdentity, RunLimits, SerialRun, adapter,
    digest::logical_digest,
    targeted::{GRID, TargetTrie, Targeting, baseline_tickets, proposal},
};
use serde_json::json;
use std::{collections::BTreeMap, sync::OnceLock};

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
    // Independent chance outcomes, each followed by an opponent and a target
    // whose second action has zero strategy mass but is still evaluated. The
    // exact counterfactual regret of that action is
    // (1/2) * ((1/4) * 8 + (3/4) * (-4)) = -1/2.
    let q = proposal(&[0.5, 0.5], 1).unwrap().unwrap();
    let mut zero_reach = [0.0, 0.0];
    for (chance, values) in [(0.25, [2.0, 10.0]), (0.75, [6.0, 2.0])] {
        let reach = chance * q.probability(0);
        let upstream = q.ratio(0).unwrap();
        for (regret, value) in zero_reach.iter_mut().zip(values) {
            *regret += reach * upstream * (value - values[0]);
        }
    }
    assert_eq!(zero_reach, [0.0, -0.5]);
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
        json!({"baseline":baseline,"corrected":corrected,"negative_controls":negative_controls,"chance_zero_reach":zero_reach})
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
    let exports = tempfile::tempdir().unwrap();
    let baseline_path = exports.path().join("baseline.bin");
    let observed_path = exports.path().join("observed.bin");
    rinnegan_trainer::policy::export_policy(&baseline_path, &plain).unwrap();
    rinnegan_trainer::policy::export_policy(&observed_path, &observed).unwrap();
    assert_eq!(
        std::fs::read(&baseline_path).unwrap(),
        std::fs::read(&observed_path).unwrap()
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
    let baseline_path = exports.path().join("no-match-baseline.bin");
    let nonmatch_path = exports.path().join("no-match-targeted.bin");
    rinnegan_trainer::policy::export_policy(&baseline_path, &plain).unwrap();
    rinnegan_trainer::policy::export_policy(&nonmatch_path, &no_match).unwrap();
    assert_eq!(
        std::fs::read(&baseline_path).unwrap(),
        std::fs::read(&nonmatch_path).unwrap()
    );
}

// Search the original R1 sampler's monotone grid selection directly, without
// relying on the production CDF-ticket implementation.
fn independent_tickets(policy: &[f64], action: usize) -> u64 {
    let boundary = |ordinal| {
        let (mut low, mut high) = (0, GRID);
        while low < high {
            let mid = low + (high - low) / 2;
            if choose_weighted(policy, mid as f64 / GRID as f64).unwrap() >= ordinal {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        low
    };
    boundary(action + 1) - boundary(action)
}

type TracePath = Vec<(u8, u8)>;

struct TraceOracle<'a> {
    nodes: BTreeMap<TracePath, &'a TraceEvent>,
    frozen: &'a BTreeMap<DecisionKey, Row>,
    seat: usize,
    weighted_targets: usize,
    unit_targets: usize,
}

impl TraceOracle<'_> {
    fn child(&mut self, path: &[(u8, u8)], edge: (u8, u8), upstream: f64) -> f64 {
        let mut next = path.to_vec();
        next.push(edge);
        self.visit(&next, upstream)
    }

    fn visit(&mut self, path: &[(u8, u8)], upstream: f64) -> f64 {
        let event = *self.nodes.get(path).unwrap();
        match event {
            TraceEvent::Terminal { utilities, .. } => utilities[self.seat] as f64,
            TraceEvent::Forced { .. } => self.child(path, (0, 0), upstream),
            TraceEvent::Reveal { .. } => {
                let next_street = 1 + path.iter().filter(|(tag, _)| *tag == 1).count() as u8;
                self.child(path, (1, next_street), upstream)
            }
            TraceEvent::Opponent {
                key,
                policy,
                selected,
                unit53,
                ..
            } => {
                let baseline = self.frozen.get(key).map_or_else(
                    || vec![1.0 / policy.len() as f64; policy.len()],
                    |row| rinnegan_cfr::full::regret_matching(&row.regrets).unwrap(),
                );
                let unit = unit53.unwrap();
                assert_eq!(
                    choose_weighted(policy, unit as f64 / GRID as f64).unwrap(),
                    *selected
                );
                let p = independent_tickets(&baseline, *selected);
                let q = independent_tickets(policy, *selected);
                assert!(p > 0 && q > 0);
                let ratio = p as f64 / q as f64;
                assert!(ratio <= 1.25);
                ratio * self.child(path, (0, *selected as u8), upstream * ratio)
            }
            TraceEvent::Target {
                key,
                policy,
                action_values,
                utility,
                delta,
                ..
            } => {
                let frozen = self.frozen.get(key).map_or_else(
                    || vec![1.0 / policy.len() as f64; policy.len()],
                    |row| rinnegan_cfr::full::regret_matching(&row.regrets).unwrap(),
                );
                assert_eq!(frozen, *policy);
                let values: Vec<_> = (0..policy.len())
                    .map(|i| self.child(path, (0, i as u8), upstream))
                    .collect();
                for (&actual, &expected) in action_values.iter().zip(&values) {
                    assert!((actual - expected).abs() <= 1e-10);
                }
                let node = frozen.iter().zip(&values).map(|(p, v)| p * v).sum::<f64>();
                assert!((*utility - node).abs() <= 1e-10);
                for (&actual, &value) in delta.iter().zip(&values) {
                    assert!((actual - upstream * (value - node)).abs() <= 1e-10);
                }
                if upstream != 1.0 {
                    self.weighted_targets += 1;
                } else {
                    self.unit_targets += 1;
                }
                node
            }
            TraceEvent::PrunedTarget { .. } => panic!("targeted walker cannot prune"),
        }
    }
}

fn trace_oracle(
    frozen: &BTreeMap<DecisionKey, Row>,
    report: &rinnegan_trainer::PassReport,
) -> (usize, usize) {
    let mut nodes = BTreeMap::new();
    for event in &report.trace {
        let path = match event {
            TraceEvent::Opponent { key, .. }
            | TraceEvent::Target { key, .. }
            | TraceEvent::PrunedTarget { key, .. } => &key.path,
            TraceEvent::Forced { path, .. }
            | TraceEvent::Reveal { path }
            | TraceEvent::Terminal { path, .. } => path,
        };
        let encoded = path
            .iter()
            .map(|edge| edge.encoded())
            .collect::<TracePath>();
        assert!(nodes.insert(encoded, event).is_none());
    }
    let mut oracle = TraceOracle {
        nodes,
        frozen,
        seat: report.target.index(),
        weighted_targets: 0,
        unit_targets: 0,
    };
    assert!((oracle.visit(&[], 1.0) - report.utility).abs() <= 1e-10);
    (oracle.weighted_targets, oracle.unit_targets)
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
    let mut weighted = 0;
    let mut unit = 0;
    for _ in 0..6 {
        let frozen = run.rows.clone();
        let report = run
            .run_targeted_pass(&rules, model(), &mut cache, true, &targets)
            .unwrap();
        let (weighted_targets, unit_targets) = trace_oracle(&frozen, &report);
        weighted += weighted_targets;
        unit += unit_targets;
        let telemetry = report.targeted.unwrap();
        telemetry.validate(&targets).unwrap();
        sampled += telemetry.traces.len();
        // Trie leaves reached under a correction keep that weight. A new
        // traverser sibling has its own trie node and independently tracked depth.
        assert!(telemetry.traces.iter().all(|e| e.depth <= 2));
    }
    assert!(sampled > 0);
    assert!(weighted > 0 && unit > 0);
    assert!(!run.rows.is_empty());
    println!(
        "M19_TRACE_ORACLE {}",
        json!({"sampled_examples":sampled,"weighted_targets":weighted,"unit_targets":unit})
    );
}
