use std::{fs, path::PathBuf};

use rinnegan_cfr::{
    Action, Deal, Game, InfoKey, InfoRow, Node, Profile, Rank,
    full::full_tree_deltas,
    kuhn,
    sample::{ScriptedDraws, enumerate, sample_pass},
    three_seat,
    trace::{R0, replay},
};
use serde_json::{Value, json};

const TOLERANCE: f64 = 1e-10;

fn evidence_file(name: &str, value: &Value) {
    if let Some(directory) = std::env::var_os("CFR_EVIDENCE_DIR") {
        let directory = PathBuf::from(directory);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join(name),
            serde_json::to_vec_pretty(value).unwrap(),
        )
        .unwrap();
    }
}

fn compare_game(game: &Game, profile: &Profile) -> (Value, Value, Value) {
    let exact = full_tree_deltas(game, profile).unwrap();
    let mut expectations = Vec::new();
    let mut by_traverser = Vec::new();
    let mut all_traces = Vec::new();
    let mut maximum = None::<(f64, Value)>;
    for traverser in 0..game.seats() {
        let result = enumerate(game, profile, traverser).unwrap();
        assert!((result.mass - 1.0).abs() <= 1e-12);
        assert_eq!(result.expectation.rows().len(), game.rows().len());
        assert_eq!(exact.len(), game.rows().len());
        by_traverser.push(json!({
            "traverser": traverser,
            "mass": result.mass,
            "trace_count": result.traces.len(),
        }));
        for (row_index, row) in game.rows().iter().enumerate() {
            let actual = &result.expectation.rows()[row_index];
            let expected = &exact[row_index];
            assert_eq!(row.actions.len(), actual.len());
            assert_eq!(row.actions.len(), expected.len());
            for (action_index, &action) in row.actions.iter().enumerate() {
                if row.key.actor != traverser {
                    assert_eq!(actual[action_index], 0.0, "pass updated a different seat");
                    continue;
                }
                let error = (expected[action_index] - actual[action_index]).abs();
                let entry = json!({
                    "row": row_index,
                    "key": row.key,
                    "action_index": action_index,
                    "action": action,
                    "expected": expected[action_index],
                    "observed": actual[action_index],
                    "abs_error": error,
                });
                assert!(error <= TOLERANCE, "frozen expectation mismatch: {entry}");
                if maximum.as_ref().is_none_or(|(largest, _)| error > *largest) {
                    maximum = Some((error, entry.clone()));
                }
                expectations.push(entry);
            }
        }
        all_traces.push(serde_json::to_value(result).unwrap());
    }
    let entries = game
        .rows()
        .iter()
        .map(|row| row.actions.len())
        .sum::<usize>();
    assert_eq!(expectations.len(), entries);
    let (maximum_error, maximum_entry) = maximum.unwrap();

    let seed = 17;
    let mut first = R0::new(game, seed);
    let passes: Vec<_> = (0..2 * game.seats())
        .map(|_| first.advance(game).unwrap())
        .collect();
    for (index, pass) in passes.iter().enumerate() {
        assert_eq!(pass.pass, index as u64);
        assert_eq!(pass.sample.traverser, index % game.seats());
    }
    let second = replay(game, seed, &passes).unwrap();
    assert_eq!(first.regrets(), second.regrets());
    assert_eq!(first.next_pass(), second.next_pass());

    let summary = json!({
        "action_entries": entries,
        "max_error": maximum_error,
        "max_error_entry": maximum_entry,
        "traversers": by_traverser,
        "expectations": expectations,
        "replay_passes": passes,
        "replay_regrets": first.regrets(),
    });
    let traces = json!({
        "domain": game.rows(),
        "deals": game.deals(),
        "policy": profile.rows(),
        "enumerations": all_traces,
        "expectations": expectations,
    });
    let replay_evidence = json!({
        "domain": game.rows(),
        "deals": game.deals(),
        "passes": passes,
        "final_regrets": first.regrets(),
    });
    (summary, traces, replay_evidence)
}

#[test]
fn frozen_expectation() {
    let kuhn = kuhn::game().unwrap();
    let kuhn_profile = kuhn::frozen_profile(&kuhn).unwrap();
    let three = three_seat::game().unwrap();
    let three_profile = three_seat::frozen_profile(&three).unwrap();
    let (kuhn_summary, kuhn_traces, kuhn_replay) = compare_game(&kuhn, &kuhn_profile);
    let (three_summary, three_traces, three_replay) = compare_game(&three, &three_profile);
    assert_eq!(kuhn_summary["action_entries"], 24);
    evidence_file(
        "phase07-traces.json",
        &json!({"kuhn": kuhn_traces, "three_seat": three_traces}),
    );
    evidence_file(
        "phase07-r0.json",
        &json!({"kuhn": kuhn_replay, "three_seat": three_replay}),
    );
    println!(
        "PHASE07_CFR={}",
        json!({"games": {"kuhn": kuhn_summary, "three_seat": three_summary}})
    );
}

#[test]
fn zero_reach() {
    let game = kuhn::game().unwrap();
    let profile = kuhn::frozen_profile(&game).unwrap();
    let mut zero_with_advantage = false;
    let mut deterministic_draws = 0;
    for traverser in 0..game.seats() {
        let result = enumerate(&game, &profile, traverser).unwrap();
        for pass in &result.traces {
            for reached in &pass.own {
                let row = reached.row;
                assert_eq!(game.rows()[row].key.actor, traverser);
                for (probability, delta) in profile.row(row).iter().zip(&pass.delta.rows()[row]) {
                    zero_with_advantage |= *probability == 0.0 && *delta != 0.0;
                }
            }
            for draw in &pass.opponents {
                let row = profile.row(draw.row);
                assert!(
                    row[draw.choice.index] > 0.0,
                    "sampled probability-zero opponent action"
                );
                deterministic_draws += usize::from(row.contains(&1.0));
            }
        }
    }
    assert!(
        zero_with_advantage,
        "zero-mass own actions must receive nonzero regret when advantageous"
    );
    assert!(
        deterministic_draws > 0,
        "fixture must exercise deterministic opponent draws"
    );
}

fn row(actor: usize, private_rank: Rank, history: Vec<Action>, actions: Vec<Action>) -> InfoRow {
    InfoRow {
        key: InfoKey {
            actor,
            private_rank,
            history,
            public_rank: None,
        },
        actions,
    }
}

// The opponent chooses a .25-probability bet; the target's zero-mass call
// improves utility by exactly eight. These literal values are independent
// of either estimator.
fn double_weight_fixture() -> (Game, Profile) {
    let game = Game::new(
        2,
        vec![
            row(0, Rank::Jack, vec![], vec![Action::Check, Action::Bet]),
            row(
                1,
                Rank::Queen,
                vec![Action::Bet],
                vec![Action::Fold, Action::Call],
            ),
        ],
        vec![
            Node::Terminal([0.0, 0.0, 0.0]),
            Node::Terminal([-8.0, 8.0, 0.0]),
            Node::Decision {
                row: 1,
                children: vec![0, 1],
            },
            Node::Decision {
                row: 0,
                children: vec![0, 2],
            },
        ],
        vec![Deal {
            root: 3,
            probability: 1.0,
            private: [Rank::Jack, Rank::Queen, Rank::King],
            public: None,
            physical: [0, 1, 2],
        }],
    )
    .unwrap();
    let profile = Profile::new(&game, vec![vec![0.75, 0.25], vec![1.0, 0.0]]).unwrap();
    (game, profile)
}

#[test]
fn double_weight() {
    let (game, profile) = double_weight_fixture();
    let mut source = ScriptedDraws::new(&[0, 1]);
    let pass = sample_pass(&game, &profile, 1, &mut source).unwrap();
    let result = enumerate(&game, &profile, 1).unwrap();
    let observed = result.expectation.rows()[1][1];
    // This error message is the disposable mutation probe's failure gate.
    assert!(
        (observed - 2.0).abs() <= 1e-12,
        "external sampling weighs reach twice: expected 2, actual {observed}"
    );
    assert_eq!(pass.delta.rows()[1], [0.0, 8.0]);
    assert_eq!(pass.trace_mass, 0.25);
    assert_eq!(full_tree_deltas(&game, &profile).unwrap()[1], [0.0, 2.0]);

    // Independent three-seat reach arithmetic from the acceptance matrix.
    let values = [2.0, 10.0];
    let node_value = 0.75 * values[0] + 0.25 * values[1];
    let expected = values.map(|action_value| (0.25 * 0.5) * (action_value - node_value));
    assert_eq!(node_value, 4.0);
    assert_eq!(expected, [-0.25, 0.75]);
}
