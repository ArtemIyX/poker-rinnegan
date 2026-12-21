//! Phase 10 integration gates: canonical feature isolation and verified assignment.

use std::{collections::HashSet, fs, time::Instant};

use rinnegan_abstraction::{
    CardInput,
    artifact::{ArtifactSpec, VerifiedArtifact, build_artifact},
    cache::AssignmentCache,
    corpus::{build_corpus, canonical_input},
    features::{feature, feature_input, river_equity},
};
use rinnegan_cards::{Card, Deal, best_seven};
use rinnegan_game::{
    Action, Chips, HandContext, PublicState, RawRules, Seat, Street, apply, observe_actor,
    reveal_next,
};
use serde_json::{Value, json};

const SEED: u64 = 17;
const STREETS: [Street; 3] = [Street::Flop, Street::Turn, Street::River];
const SPEC: ArtifactSpec = ArtifactSpec {
    seed: SEED,
    buckets: [4; 3],
    training_count: 128,
    held_out_count: 32,
    card_budget_bytes: 8 << 20,
};

fn card(id: u8) -> Card {
    Card::try_from(id).unwrap()
}

fn model() -> VerifiedArtifact {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("manifest.json");
    build_artifact(&path, SPEC).unwrap();
    VerifiedArtifact::load(&path, SPEC).unwrap()
}

fn permutations() -> Vec<[u8; 4]> {
    let mut result = Vec::with_capacity(24);
    for a in 0..4 {
        for b in 0..4 {
            for c in 0..4 {
                for d in 0..4 {
                    if a != b && a != c && a != d && b != c && b != d && c != d {
                        result.push([a, b, c, d]);
                    }
                }
            }
        }
    }
    assert_eq!(result.len(), 24);
    result
}

fn suit_rename(input: &CardInput, permutation: &[u8; 4]) -> CardInput {
    let rename = |c: Card| card(c.id() / 4 * 4 + permutation[usize::from(c.suit())]);
    let hole = input.hole_cards().map(rename);
    let board: Vec<_> = input.board().iter().copied().map(rename).collect();
    CardInput::new(input.street(), hole, &board).unwrap()
}

#[test]
fn no_leak() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("manifest.json");
    let model = build_artifact(&path, SPEC).unwrap();
    let mut rows = Vec::new();
    for (index, street) in STREETS.into_iter().enumerate() {
        let corpus = build_corpus(street, SEED, SPEC.training_count, SPEC.held_out_count).unwrap();
        let train: HashSet<_> = corpus.training.iter().map(|sample| sample.key).collect();
        let held: HashSet<_> = corpus.held_out.iter().map(|sample| sample.key).collect();
        assert_eq!(train.len(), SPEC.training_count);
        assert_eq!(held.len(), SPEC.held_out_count);
        assert!(train.is_disjoint(&held));
        let manifest = &model.manifest().streets[index];
        assert_eq!(manifest.training_digest, corpus.training_digest);
        assert_eq!(manifest.held_out_digest, corpus.held_out_digest);
        let draws = corpus
            .training
            .iter()
            .chain(&corpus.held_out)
            .map(|s| s.multiplicity)
            .sum::<u64>();
        assert_eq!(draws, corpus.physical_draws);

        // Independent streams must preserve each observation's feature even
        // when processed in reverse corpus order.
        let selected = &corpus.held_out[..4];
        let forward: Vec<_> = selected
            .iter()
            .map(|sample| feature(sample.key, SEED).unwrap())
            .collect();
        let mut backward: Vec<_> = selected
            .iter()
            .rev()
            .map(|sample| feature(sample.key, SEED).unwrap())
            .collect();
        backward.reverse();
        assert_eq!(forward, backward);
        rows.push(json!({
            "street": street,
            "training_count": train.len(),
            "held_out_count": held.len(),
            "physical_draws": draws,
            "training_digest": corpus.training_digest,
            "held_out_digest": corpus.held_out_digest,
            "intersection": 0,
            "order_independent_features": forward,
        }));
    }

    // Reject a modified feature identity before this model can serve lookups.
    let original = fs::read(&path).unwrap();
    let mut changed: Value = serde_json::from_slice(&original).unwrap();
    changed["feature_digest"] = json!("0".repeat(64));
    fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
    let rejected =
        VerifiedArtifact::load(&path, SPEC).expect_err("mismatched feature digest accepted");
    let diagnostic = rejected.to_string().to_ascii_lowercase();
    assert!(
        diagnostic.contains("feature") || diagnostic.contains("digest"),
        "{diagnostic}"
    );
    fs::write(&path, original).unwrap();
    assert_eq!(
        model.identity(),
        VerifiedArtifact::load(&path, SPEC).unwrap().identity()
    );
    println!(
        "PHASE10_NO_LEAK={}",
        json!({
            "splits": rows,
            "mismatched_feature_digest_rejected": true,
            "restored_identity": blake3::Hash::from(model.identity()).to_hex().to_string(),
        })
    );
}

#[test]
fn tie_board() {
    let model = model();
    let board = [32, 36, 40, 44, 48].map(card);
    let hole = [card(1), card(7)];
    let input = CardInput::new(Street::River, hole, &board).unwrap();
    let counts = river_equity(&input).unwrap();
    assert_eq!((counts.wins, counts.ties, counts.losses), (0, 990, 0));
    assert_eq!(counts.equity(), 0.5);

    // Independent pair enumeration and existing exhaustive evaluator.
    let unknown: Vec<_> = (0..52)
        .map(card)
        .filter(|c| !board.contains(c) && !hole.contains(c))
        .collect();
    assert_eq!(unknown.len(), 45);
    let hero = best_seven([
        hole[0], hole[1], board[0], board[1], board[2], board[3], board[4],
    ])
    .unwrap();
    let mut pairs = HashSet::new();
    for (index, &first) in unknown.iter().enumerate() {
        for &second in &unknown[index + 1..] {
            assert!(pairs.insert([first.id(), second.id()]));
            assert_eq!(
                hero,
                best_seven([
                    first, second, board[0], board[1], board[2], board[3], board[4]
                ])
                .unwrap()
            );
        }
    }
    assert_eq!(pairs.len(), 45 * 44 / 2);
    let values = feature_input(&input, SEED).unwrap();
    assert_eq!(values, vec![0.5]);
    let id = model.assign(&input).unwrap().bucket;
    assert!(id < 4);
    for permutation in permutations() {
        let renamed = suit_rename(&input, &permutation);
        assert_eq!(input.canonical(), renamed.canonical());
        assert_eq!(feature_input(&renamed, SEED).unwrap(), values);
        assert_eq!(model.assign(&renamed).unwrap().bucket, id);
    }
    println!(
        "PHASE10_TIE_BOARD={}",
        json!({
            "wins": counts.wins, "ties": counts.ties, "losses": counts.losses,
            "equity": counts.equity(), "distinct_pairs": pairs.len(),
            "bucket": id, "suit_permutations": 24,
        })
    );
}

fn hidden_flop(swapped: bool) -> CardInput {
    let mut holes = [[0, 1], [4, 5], [8, 9], [12, 13], [16, 17], [20, 21]];
    let mut board = [32, 36, 40, 44, 48];
    if swapped {
        std::mem::swap(&mut holes[Seat::Btn.index()][1], &mut board[4]);
    }
    let context = HandContext::new(
        if swapped { "hidden-swap" } else { "original" },
        Deal::from_ids(holes, board).unwrap(),
    )
    .unwrap();
    let rules = toml::from_str::<RawRules>(include_str!("../../../configs/rules/sixmax-v1.toml"))
        .unwrap()
        .validate()
        .unwrap();
    let mut state = PublicState::with_context(&rules, &context).unwrap();
    state = apply(&state, Seat::Utg, Action::RaiseTo(Chips::new(250))).unwrap();
    for seat in [Seat::Hj, Seat::Co, Seat::Btn, Seat::Sb] {
        state = apply(&state, seat, Action::Fold).unwrap();
    }
    state = apply(&state, Seat::Bb, Action::Call).unwrap();
    state = reveal_next(&state, &context).unwrap();
    CardInput::try_from(&observe_actor(&state, context.deal(), Seat::Bb).unwrap()).unwrap()
}

fn latency(mut values: Vec<u128>) -> Value {
    values.sort_unstable();
    let percentile = |p: usize| values[(values.len() * p).div_ceil(100) - 1];
    let total: u128 = values.iter().sum();
    json!({
        "samples": values.len(),
        "p50_nanos": percentile(50),
        "p95_nanos": percentile(95),
        "p99_nanos": percentile(99),
        "assignments_per_second": (total != 0).then(|| values.len() as f64 * 1.0e9 / total as f64),
    })
}

#[test]
fn cache_lifetime_parity() {
    let model = model();
    let temp = tempfile::tempdir().unwrap();
    let other = build_artifact(
        &temp.path().join("manifest.json"),
        ArtifactSpec {
            seed: SEED + 1,
            ..SPEC
        },
    )
    .unwrap();
    assert_ne!(model.identity(), other.identity());
    let original = hidden_flop(false);
    let mut cache = AssignmentCache::new(AssignmentCache::slot_bytes() * 4).unwrap();
    let expected = model.assign(&original).unwrap().bucket;
    let bytes = cache.stats().bytes;
    assert!(!cache.assign(&model, &original).unwrap().hit);
    assert!(cache.assign(&model, &original).unwrap().hit);
    assert_eq!(cache.stats().deal_hits, 1);

    cache.begin_epoch(true);
    let result = cache.assign(&model, &original).unwrap();
    assert!(result.hit);
    assert_eq!(result.assignment.bucket, expected);
    assert_eq!(cache.stats().deal_hits, 0);
    assert_eq!(cache.stats().hits, 1);
    let different = cache.assign(&other, &original).unwrap();
    assert!(!different.hit);
    assert_eq!(
        different.assignment.bucket,
        other.assign(&original).unwrap().bucket
    );

    cache.begin_epoch(false);
    assert_eq!(cache.stats().bytes, bytes);
    assert_eq!(cache.stats().hits, 0);
    let result = cache.assign(&model, &original).unwrap();
    assert!(!result.hit);
    assert_eq!(result.assignment.bucket, expected);
    assert_eq!(cache.stats().misses, 1);
    println!(
        "M11_5_CACHE_LIFETIME_PARITY={}",
        json!({"retained_bucket": expected, "model_change_miss": true, "reset_miss": true})
    );
}

#[test]
fn cache_parity() {
    let model = model();
    let original = hidden_flop(false);
    let swapped = hidden_flop(true);
    assert_eq!(original.canonical(), swapped.canonical());
    let original_features = feature_input(&original, SEED).unwrap();
    assert_eq!(original_features, feature_input(&swapped, SEED).unwrap());

    let mut rows = Vec::new();
    let mut all_timings = Vec::new();
    let slots = AssignmentCache::slot_bytes();
    for street in STREETS {
        let corpus = build_corpus(street, SEED, SPEC.training_count, SPEC.held_out_count).unwrap();
        let mut inputs: Vec<_> = corpus.held_out[..4]
            .iter()
            .map(|sample| canonical_input(sample.key).unwrap())
            .collect();
        if street == Street::Flop {
            inputs.insert(0, original);
        }
        let expected: Vec<_> = inputs
            .iter()
            .map(|input| model.assign(input).unwrap().bucket)
            .collect();
        let mut orbit_cases = 0;
        for (input, &bucket) in inputs.iter().zip(&expected) {
            let values = feature_input(input, SEED).unwrap();
            for permutation in permutations() {
                let renamed = suit_rename(input, &permutation);
                assert_eq!(input.canonical(), renamed.canonical());
                assert_eq!(feature_input(&renamed, SEED).unwrap(), values);
                assert_eq!(model.assign(&renamed).unwrap().bucket, bucket);
                orbit_cases += 1;
            }
        }

        let mut mode_rows = Vec::new();
        let mut timings = Vec::new();
        for (mode, capacity, prewarm) in [
            ("off", 0, false),
            ("cold", slots * inputs.len(), false),
            ("warm", slots * inputs.len(), true),
            ("forced_eviction", slots, false),
        ] {
            let mut cache = AssignmentCache::new(capacity).unwrap();
            if prewarm {
                for input in &inputs {
                    cache.clear_deal();
                    cache.assign(&model, input).unwrap();
                }
            }
            let prior = cache.stats();
            let mut actual = Vec::new();
            let mut times = Vec::new();
            for input in &inputs {
                cache.clear_deal();
                let started = Instant::now();
                actual.push(cache.assign(&model, input).unwrap().assignment.bucket);
                times.push(started.elapsed().as_nanos());
            }
            let stats = cache.stats();
            assert_eq!(actual, expected);
            let hits = stats.hits - prior.hits;
            let misses = stats.misses - prior.misses;
            let evictions = stats.evictions - prior.evictions;
            assert_eq!(hits, if prewarm { inputs.len() as u64 } else { 0 });
            assert_eq!(misses, if prewarm { 0 } else { inputs.len() as u64 });
            assert_eq!(evictions > 0, mode == "forced_eviction");
            assert!(stats.bytes <= capacity);

            if street == Street::Flop {
                cache.clear_deal();
                assert_eq!(
                    cache.assign(&model, &swapped).unwrap().assignment.bucket,
                    expected[0]
                );
                let before = cache.stats();
                // Branch-local reuse must work even when global caching is off.
                assert_eq!(
                    cache.assign(&model, &original).unwrap().assignment.bucket,
                    expected[0]
                );
                assert_eq!(cache.stats().deal_hits, before.deal_hits + 1);
            }
            mode_rows.push(
                json!({"mode": mode, "hits": hits, "misses": misses, "evictions": evictions}),
            );
            timings
                .push(json!({"mode": mode, "peak_bytes": stats.bytes, "latency": latency(times)}));
        }
        rows.push(json!({"street": street, "bucket_ids": expected, "suit_orbit_cases": orbit_cases, "modes": mode_rows}));
        all_timings.push(json!({"street": street, "modes": timings}));
    }
    println!(
        "PHASE10_CACHE_PARITY={}",
        json!({
            "streets": rows, "hidden_swap": {
                "canonical": original.canonical().as_bytes(),
                "features": original_features,
                "bucket": model.assign(&original).unwrap().bucket,
                "deal_reuse_verified": true
            }
        })
    );
    println!("PHASE10_CACHE_TIMINGS={}", json!({"streets": all_timings}));
}
