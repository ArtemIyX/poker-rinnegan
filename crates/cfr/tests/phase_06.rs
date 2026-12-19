use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::{BufWriter, Write},
};

use rinnegan_cfr::{
    Action, Game, Node, NodeId, Profile, Rank,
    best_response::{self, ResponseReport},
    full::{self, FullTreeTrainer},
    kuhn,
};
use serde_json::{Value, json};

const EQUILIBRIUM_TOLERANCE: f64 = 1e-12;

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= EQUILIBRIUM_TOLERANCE,
        "actual {actual}, expected {expected}"
    );
}

fn child(game: &Game, node: NodeId, action: Action) -> NodeId {
    let Node::Decision { row, children } = game.node(node) else {
        panic!("expected decision");
    };
    let index = game.rows()[*row]
        .actions
        .iter()
        .position(|a| *a == action)
        .expect("legal action");
    children[index]
}

#[test]
fn kuhn_deals() {
    let game = kuhn::game().unwrap();
    assert_eq!(game.seats(), 2);
    assert_eq!(game.rows().len(), 12);
    assert_eq!(
        game.rows()
            .iter()
            .map(|row| row.actions.len())
            .sum::<usize>(),
        24
    );

    let mut ordered_deals = BTreeSet::new();
    let mut chance_mass = 0.0;
    for deal in game.deals() {
        let [first, second, _] = deal.private;
        assert_ne!(first, second);
        assert!(ordered_deals.insert((first, second)));
        close(deal.probability, 1.0 / 6.0);
        chance_mass += deal.probability;
        let terminal = child(&game, child(&game, deal.root, Action::Check), Action::Check);
        let Node::Terminal(utilities) = game.node(terminal) else {
            panic!("check-check must end the hand");
        };
        let expected = if first > second { 1.0 } else { -1.0 };
        assert_eq!(*utilities, [expected, -expected, 0.0]);
    }
    assert_eq!(ordered_deals.len(), 6);
    close(chance_mass, 1.0);
}

#[test]
fn regret_vector() {
    let policy = full::regret_matching(&[-2.0, 3.0, 1.0]).unwrap();
    assert_eq!(policy, [0.0, 0.75, 0.25]);
    let (value, delta) = full::unit_regrets(&policy, &[-5.0, 2.0, 6.0]).unwrap();
    assert_eq!(value, 3.0);
    assert_eq!(delta, [-8.0, -1.0, 3.0]);
    assert_eq!(full::regret_matching(&[0.0, -2.0]).unwrap(), [0.5, 0.5]);
}

// Independent terminal-payoff formula per ordered rank pair, using the
// four decision types rather than traversing the production game tree.
fn seat0_value(rank0: usize, rank1: usize, bet0: f64, call0: f64, bet1: f64, call1: f64) -> f64 {
    let showdown = if rank0 > rank1 { 1.0 } else { -1.0 };
    bet0 * ((1.0 - call1) + call1 * 2.0 * showdown)
        + (1.0 - bet0) * ((1.0 - bet1) * showdown + bet1 * (call0 * 2.0 * showdown - (1.0 - call0)))
}

type DecisionVectors = [[f64; 3]; 4];

fn vectors(game: &Game, profile: &Profile) -> DecisionVectors {
    let mut result = [[f64::NAN; 3]; 4];
    for (index, row) in game.rows().iter().enumerate() {
        let rank = match row.key.private_rank {
            Rank::Jack => 0,
            Rank::Queen => 1,
            Rank::King => 2,
        };
        let (decision, action) = match (row.key.actor, row.key.history.as_slice()) {
            (0, []) => (0, Action::Bet),
            (0, [Action::Check, Action::Bet]) => (1, Action::Call),
            (1, [Action::Check]) => (2, Action::Bet),
            (1, [Action::Bet]) => (3, Action::Call),
            _ => panic!("unexpected Kuhn information set"),
        };
        let action_index = row.actions.iter().position(|a| *a == action).unwrap();
        assert!(result[decision][rank].is_nan());
        result[decision][rank] = profile.row(index)[action_index];
    }
    assert!(result.iter().flatten().all(|p| p.is_finite()));
    result
}

fn independent_value(policy: &DecisionVectors) -> f64 {
    let mut value = 0.0;
    for rank0 in 0..3 {
        for rank1 in 0..3 {
            if rank0 != rank1 {
                value += seat0_value(
                    rank0,
                    rank1,
                    policy[0][rank0],
                    policy[1][rank0],
                    policy[2][rank1],
                    policy[3][rank1],
                ) / 6.0;
            }
        }
    }
    value
}

// Enumerate 2^6 complete pure plans. Each target decision is a function
// of its public history and its own rank only, shared across all deals.
fn pure_response(policy: &DecisionVectors, seat: usize) -> f64 {
    (0_u8..64)
        .map(|plan| {
            let mut candidate = *policy;
            for (kind, decision) in candidate[2 * seat..2 * seat + 2].iter_mut().enumerate() {
                for (rank, probability) in decision.iter_mut().enumerate() {
                    *probability = f64::from((plan >> (kind * 3 + rank)) & 1);
                }
            }
            let value = independent_value(&candidate);
            if seat == 0 { value } else { -value }
        })
        .fold(f64::NEG_INFINITY, f64::max)
}

fn checkpoint(game: &Game, trainer: &FullTreeTrainer<'_>) -> Value {
    let profile = trainer.average().profile().unwrap();
    let report = best_response::report(game, &profile).unwrap();
    let policy = vectors(game, &profile);
    let independent = [pure_response(&policy, 0), pure_response(&policy, 1)];
    for (actual, expected) in report.response_values.iter().zip(independent) {
        close(*actual, expected);
    }
    close(report.profile_values[0], independent_value(&policy));
    report_json(trainer.iterations(), &report, independent)
}

fn report_json(iteration: u64, report: &ResponseReport, independent: [f64; 2]) -> Value {
    json!({
        "iteration": iteration,
        "profile_values": report.profile_values,
        "response_values": report.response_values,
        "independent_response_values": independent,
        "gains": report.gains,
        "nash_conv": report.nash_conv,
        "exploitability": report.exploitability,
    })
}

fn digest_snapshot(trainer: &FullTreeTrainer<'_>) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(&trainer.iterations().to_le_bytes());
    for value in trainer
        .regrets()
        .iter()
        .flatten()
        .chain(trainer.average().numerators().iter().flatten())
        .chain(trainer.average().denominators())
    {
        hash.update(&value.to_bits().to_le_bytes());
    }
    hash.finalize()
}

#[test]
fn kuhn_value() {
    let game = kuhn::game().unwrap();
    let equilibrium = kuhn::equilibrium(&game).unwrap();
    let equilibrium_vectors = vectors(&game, &equilibrium);
    let report = best_response::report(&game, &equilibrium).unwrap();
    let independent = [
        pure_response(&equilibrium_vectors, 0),
        pure_response(&equilibrium_vectors, 1),
    ];
    close(independent_value(&equilibrium_vectors), -1.0 / 18.0);
    close(report.profile_values[0], -1.0 / 18.0);
    close(report.profile_values[1], 1.0 / 18.0);
    for (seat, response) in independent.iter().enumerate() {
        close(report.response_values[seat], *response);
        close(report.gains[seat], 0.0);
    }
    close(report.exploitability.unwrap(), 0.0);
    let equilibrium_json = report_json(0, &report, independent);
    let mut trainer = FullTreeTrainer::new(&game);
    let mut trace = std::env::var_os("CFR_EVIDENCE_DIR").map(|directory| {
        let path = std::path::PathBuf::from(directory).join("phase06-iterations.jsonl");
        BufWriter::new(
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)
                .unwrap(),
        )
    });
    let mut checkpoints = Vec::new();
    for iteration in 1..=100_000 {
        trainer.iterate().unwrap();
        if let Some(trace) = &mut trace {
            writeln!(
                trace,
                "{{\"iteration\":{},\"digest\":\"{}\"}}",
                iteration,
                digest_snapshot(&trainer).to_hex()
            )
            .unwrap();
        }
        if [10, 100, 1_000, 10_000, 100_000].contains(&iteration) {
            checkpoints.push(checkpoint(&game, &trainer));
        }
    }
    if let Some(trace) = &mut trace {
        trace.flush().unwrap();
    }
    let final_profile = trainer.average().profile().unwrap();
    let final_report = best_response::report(&game, &final_profile).unwrap();
    assert!(final_report.exploitability.unwrap() < 0.01);
    let average = game
        .rows()
        .iter()
        .enumerate()
        .map(|(index, row)| {
            json!({
                "key": row.key,
                "actions": row.actions,
                "denominator": trainer.average().denominators()[index],
                "defined": trainer.average().row(index).is_some(),
                "policy": final_profile.row(index),
            })
        })
        .collect::<Vec<_>>();
    println!(
        "PHASE06_CFR={}",
        json!({
            "deals": game.deals().len(),
            "infosets": game.rows().len(),
            "action_entries": game.rows().iter().map(|row| row.actions.len()).sum::<usize>(),
            "equilibrium": equilibrium_json,
            "checkpoints": checkpoints,
            "average": average,
        })
    );
}
