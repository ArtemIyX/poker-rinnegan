//! Card artifact command entrypoints and release diagnostics.
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use rinnegan_abstraction::{
    CardInput,
    artifact::{ArtifactError, ArtifactSpec, VerifiedArtifact, assignment_digest, build_artifact},
    cache::AssignmentCache,
    corpus::{CorpusSample, build_corpus, canonical_input},
    features::{feature, feature_input, river_equity},
};
use rinnegan_cards::{Card, RevealStage, deal};
use rinnegan_game::{Seat, Street, observe_cards};
use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::config::{ConfigError, card_config};

const STREETS: [Street; 3] = [Street::Flop, Street::Turn, Street::River];
const BENCH_SAMPLES: usize = 16;
const REPLAY_STACK_BYTES: usize = 512 << 10;
const MAX_REPLAY_WORKERS: usize = 16;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CardsMode {
    Build,
    Verify,
}

#[derive(Debug, Error)]
pub enum CardsError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Artifact(#[from] ArtifactError),
    #[error("diagnostic failed: {0}")]
    Diagnostic(String),
}

impl CardsError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Config(error) => error.exit_code(),
            Self::Artifact(ArtifactError::Io(_)) => 4,
            Self::Artifact(_) | Self::Diagnostic(_) => 2,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(error) => error.code(),
            Self::Artifact(ArtifactError::Io(_)) => "IO",
            Self::Artifact(_) | Self::Diagnostic(_) => "ARTIFACT",
        }
    }
}

fn diagnostic(error: impl std::fmt::Display) -> CardsError {
    CardsError::Diagnostic(error.to_string())
}

#[derive(Debug, Serialize)]
pub struct CardReceipt {
    status: &'static str,
    mode: CardsMode,
    profile: String,
    artifact_path: PathBuf,
    artifact_identity: String,
    manifest: Value,
    assignments: Vec<Value>,
    scenario_checks: Vec<Value>,
    memory: Value,
    qualification: Value,
    timings: Value,
}

/// Execute a card lifecycle operation against an admitted profile.
pub fn run(
    config_path: &Path,
    output: Option<&Path>,
    mode: CardsMode,
) -> Result<CardReceipt, CardsError> {
    let config = card_config(config_path, output)?;
    let spec = config.artifact_spec;
    let started = Instant::now();
    let model = match mode {
        CardsMode::Build => build_artifact(&config.manifest_path, spec)?,
        CardsMode::Verify => VerifiedArtifact::load(&config.manifest_path, spec)?,
    };
    let model_open_nanos = nanos(started);
    let diagnostics = Instant::now();

    let model_bytes = model.model_bytes();
    let scratch_bytes = model.scratch_bytes();
    let cache_budget = spec
        .card_budget_bytes
        .checked_sub(model_bytes)
        .and_then(|remaining| remaining.checked_sub(scratch_bytes))
        .ok_or_else(|| diagnostic("model and scratch exceed the card reservation"))?;

    let mut assignments = Vec::with_capacity(STREETS.len());
    let mut benchmarks = Vec::with_capacity(STREETS.len());
    for (index, street) in STREETS.into_iter().enumerate() {
        let corpus = build_corpus(street, spec.seed, spec.training_count, spec.held_out_count)
            .map_err(diagnostic)?;
        let ids = held_out_ids(&model, spec, street, &corpus.held_out)?;
        let digest = assignment_digest(&ids);
        let expected = &model.manifest().streets[index];
        if expected.training_digest != corpus.training_digest
            || expected.held_out_digest != corpus.held_out_digest
            || expected.held_out_assignment_digest != digest
        {
            return Err(diagnostic(format!("{street:?} held-out replay mismatch")));
        }
        assignments.push(json!({
            "street": street,
            "training_digest": corpus.training_digest,
            "held_out_digest": corpus.held_out_digest,
            "assignment_digest": digest,
            "bucket_ids": ids,
            "sample_count": corpus.held_out.len(),
            "training_count": corpus.training.len(),
            "physical_draws": corpus.physical_draws,
            "training_physical_draws": corpus.training.iter().map(|sample| sample.multiplicity).sum::<u64>(),
            "held_out_physical_draws": corpus.held_out.iter().map(|sample| sample.multiplicity).sum::<u64>(),
        }));
        let inputs = corpus
            .held_out
            .iter()
            .take(BENCH_SAMPLES)
            .map(|sample| canonical_input(sample.key).map_err(diagnostic))
            .collect::<Result<Vec<_>, _>>()?;
        benchmarks.push(benchmark_street(
            &model,
            spec.seed,
            street,
            &inputs,
            cache_budget,
        )?);
    }
    let scenario_checks = scenario_checks(&model, spec.seed)?;
    Ok(CardReceipt {
        status: "verified",
        mode,
        profile: config.profile,
        artifact_path: config.manifest_path,
        artifact_identity: blake3::Hash::from(model.identity()).to_hex().to_string(),
        manifest: serde_json::to_value(model.manifest()).map_err(diagnostic)?,
        assignments,
        scenario_checks,
        memory: json!({
            "card_budget_bytes": spec.card_budget_bytes,
            "model_bytes": model_bytes,
            "feature_scratch_bytes": scratch_bytes,
            "cache_budget_bytes": cache_budget,
        }),
        qualification: json!({
            "card_stage_admitted": true,
            "full_profile_admitted": config.full_profile_admitted,
            "full_profile_error": config.full_profile_error,
            "host": config.host,
        }),
        timings: json!({
            "model_open_nanos": model_open_nanos,
            "diagnostics_nanos": nanos(diagnostics),
            "streets": benchmarks,
        }),
    })
}

fn held_out_ids(
    model: &VerifiedArtifact,
    spec: ArtifactSpec,
    street: Street,
    samples: &[CorpusSample],
) -> Result<Vec<u16>, CardsError> {
    // Each observation has its own stable stream. Parallel work is joined
    // in the corpus's original order, independent of host scheduling.
    // Charge both replay thread stacks and per-worker feature scratch space.
    // The full corpus is alive while held-out assignments are being rebuilt.
    let samples_bytes = spec
        .training_count
        .checked_add(
            spec.held_out_count
                .checked_mul(2)
                .ok_or_else(|| diagnostic("corpus size overflow"))?,
        )
        .and_then(|count| count.checked_mul(std::mem::size_of::<CorpusSample>()))
        .ok_or_else(|| diagnostic("corpus byte overflow"))?;
    let ids_bytes = samples
        .len()
        .checked_mul(2 * std::mem::size_of::<u16>())
        .ok_or_else(|| diagnostic("assignment byte overflow"))?;
    let remaining = spec
        .card_budget_bytes
        .checked_sub(model.model_bytes())
        .and_then(|bytes| bytes.checked_sub(samples_bytes))
        .and_then(|bytes| bytes.checked_sub(ids_bytes))
        .ok_or_else(|| diagnostic("held-out corpus exceeds the card reservation"))?;
    if remaining < model.scratch_bytes() {
        return Err(diagnostic("insufficient feature scratch budget"));
    }
    let per_worker = REPLAY_STACK_BYTES
        .checked_add(model.scratch_bytes())
        .ok_or_else(|| diagnostic("worker scratch overflow"))?;
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(MAX_REPLAY_WORKERS)
        .min(remaining / per_worker);
    let assign_chunk = |chunk: &[CorpusSample]| {
        chunk
            .iter()
            .map(|sample| {
                let values = feature(sample.key, spec.seed).map_err(diagnostic)?;
                Ok(model.assign_features(street, &values)?.bucket)
            })
            .collect::<Result<Vec<u16>, CardsError>>()
    };
    if samples.len() <= 32 || workers <= 1 {
        return assign_chunk(samples);
    }
    let chunk_size = samples.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles = samples
            .chunks(chunk_size)
            .map(|chunk| {
                std::thread::Builder::new()
                    .stack_size(REPLAY_STACK_BYTES)
                    .spawn_scoped(scope, move || assign_chunk(chunk))
                    .map_err(diagnostic)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut ids = Vec::with_capacity(samples.len());
        for handle in handles {
            let group = handle
                .join()
                .map_err(|_| diagnostic("held-out assignment worker failed"))??;
            ids.extend(group);
        }
        Ok(ids)
    })
}

fn nanos(started: Instant) -> u128 {
    started.elapsed().as_nanos()
}

fn distribution(mut times: Vec<u128>) -> Value {
    times.sort_unstable();
    let percentile = |numerator: usize| {
        let index = (times.len() * numerator).div_ceil(100).saturating_sub(1);
        times.get(index).copied().unwrap_or(0)
    };
    let total: u128 = times.iter().sum();
    json!({
        "samples": times.len(),
        "p50_nanos": percentile(50),
        "p95_nanos": percentile(95),
        "p99_nanos": percentile(99),
        "total_nanos": total,
        "assignments_per_second": (total != 0).then(|| (times.len() as f64) * 1.0e9 / total as f64),
    })
}

fn benchmark_street(
    model: &VerifiedArtifact,
    seed: u64,
    street: Street,
    inputs: &[CardInput],
    cache_budget: usize,
) -> Result<Value, CardsError> {
    let mut times = Vec::with_capacity(inputs.len());
    let mut feature_times = Vec::with_capacity(inputs.len());
    let mut lookup_times = Vec::with_capacity(inputs.len());
    let mut expected = Vec::with_capacity(inputs.len());
    for input in inputs {
        let started = Instant::now();
        let values = feature_input(input, seed).map_err(diagnostic)?;
        feature_times.push(nanos(started));
        let started = Instant::now();
        expected.push(model.assign_features(street, &values)?.bucket);
        lookup_times.push(nanos(started));
    }

    // One common input order, repeated from initialized empty caches for
    // off/cold/evict and from a populated cache for warm.
    let slots = AssignmentCache::slot_bytes();
    let warm_bytes = slots
        .checked_mul(inputs.len().max(1))
        .ok_or_else(|| diagnostic("cache benchmark byte overflow"))?;
    if warm_bytes > cache_budget {
        return Err(diagnostic("insufficient cache budget for warm benchmark"));
    }
    let mut modes = Vec::with_capacity(4);
    for (mode, capacity, prewarm) in [
        ("off", 0, false),
        ("cold", warm_bytes, false),
        ("warm", warm_bytes, true),
        ("forced_eviction", slots, false),
    ] {
        let mut cache = AssignmentCache::new(capacity)?;
        if prewarm {
            for input in inputs {
                cache.clear_deal();
                cache.assign(model, input)?;
            }
        }
        let prior = cache.stats();
        times.clear();
        let mut actual = Vec::with_capacity(inputs.len());
        for input in inputs {
            // Deal-local storage is exercised separately. This isolates
            // the global cache mode and prevents a hit from masking a miss.
            cache.clear_deal();
            let started = Instant::now();
            let assigned = cache.assign(model, input)?;
            times.push(nanos(started));
            actual.push(assigned.assignment.bucket);
        }
        if actual != expected {
            return Err(diagnostic(format!(
                "{street:?} {mode} cache parity failure"
            )));
        }
        let after = cache.stats();
        let hits = after.hits - prior.hits;
        let misses = after.misses - prior.misses;
        let evictions = after.evictions - prior.evictions;
        if (mode == "warm" && hits != inputs.len() as u64)
            || (mode != "warm" && misses != inputs.len() as u64)
            || (mode == "forced_eviction" && evictions == 0)
        {
            return Err(diagnostic(format!(
                "{street:?} {mode} benchmark did not exercise expected cache path"
            )));
        }
        modes.push(json!({
            "mode": mode,
            "hits": hits,
            "misses": misses,
            "evictions": evictions,
            "hit_rate": hits as f64 / inputs.len() as f64,
            "peak_cache_bytes": after.bytes,
            "latency": distribution(times.clone()),
        }));
    }

    let stage = match street {
        Street::Flop => RevealStage::Flop,
        Street::Turn => RevealStage::Turn,
        Street::River => RevealStage::River,
        Street::Preflop => return Err(diagnostic("postflop benchmark requires a postflop street")),
    };
    times.clear();
    for pass in 0..inputs.len() {
        let started = Instant::now();
        let private = deal(seed, pass as u64);
        let observation = observe_cards(&private, Seat::Bb, stage).map_err(diagnostic)?;
        let input = CardInput::new(street, observation.hole_cards(), observation.board())
            .map_err(diagnostic)?;
        std::hint::black_box(model.assign(&input)?);
        times.push(nanos(started));
    }
    Ok(json!({
        "street": street,
        "feature": distribution(feature_times),
        "nearest_center": distribution(lookup_times),
        "cache_modes": modes,
        "end_to_end_deal_observation_assignment": distribution(times),
    }))
}

fn scenario_checks(model: &VerifiedArtifact, seed: u64) -> Result<Vec<Value>, CardsError> {
    // Physical card IDs encode rank * 4 + suit. Grouped board prefixes
    // preserve prior street order. These independent cards are review
    // fixtures, excluded from fitting and restart selection.
    let cases = [
        (
            "royal_flush_board",
            Street::River,
            [1, 7],
            [32, 36, 40, 44, 48],
        ),
        ("paired_board", Street::Flop, [48, 9], [0, 1, 25, 30, 43]),
        ("strong_draw", Street::Flop, [32, 36], [40, 44, 1, 14, 25]),
        ("blocker", Street::Turn, [48, 5], [44, 40, 36, 1, 26]),
        ("nut_hand", Street::River, [48, 44], [40, 36, 32, 5, 10]),
        (
            "dominated_kickers",
            Street::River,
            [48, 1],
            [49, 40, 29, 22, 11],
        ),
    ];
    let mut rows = Vec::with_capacity(cases.len());
    for (label, street, hole, board) in cases {
        let hole = hole.map(|id| Card::try_from(id).expect("fixed fixture uses legal cards"));
        let board = board.map(|id| Card::try_from(id).expect("fixed fixture uses legal cards"));
        let input =
            CardInput::new(street, hole, &board[..street.visible_count()]).map_err(diagnostic)?;
        let values = feature_input(&input, seed).map_err(diagnostic)?;
        let assigned = model.assign_features(street, &values)?;
        let mut orbit_cases = 0;
        for a in 0..4 {
            for b in 0..4 {
                for c in 0..4 {
                    for d in 0..4 {
                        if a == b || a == c || a == d || b == c || b == d || c == d {
                            continue;
                        }
                        let permutation = [a, b, c, d];
                        let rename = |c: Card| {
                            Card::try_from(c.id() / 4 * 4 + permutation[usize::from(c.suit())])
                                .expect("suit permutation stays in the card domain")
                        };
                        let renamed_hole = hole.map(rename);
                        let renamed_board = board.map(rename);
                        let renamed = CardInput::new(
                            street,
                            renamed_hole,
                            &renamed_board[..street.visible_count()],
                        )
                        .map_err(diagnostic)?;
                        let renamed_values = feature_input(&renamed, seed).map_err(diagnostic)?;
                        if renamed.canonical() != input.canonical()
                            || renamed_values != values
                            || model.assign_features(street, &renamed_values)?.bucket
                                != assigned.bucket
                        {
                            return Err(diagnostic(format!(
                                "{label} suit permutation changed assignment"
                            )));
                        }
                        orbit_cases += 1;
                    }
                }
            }
        }
        let tie_counts = if label == "royal_flush_board" {
            let counts = river_equity(&input).map_err(diagnostic)?;
            if counts.wins != 0
                || counts.ties != 990
                || counts.losses != 0
                || counts.equity() != 0.5
            {
                return Err(diagnostic("royal flush board did not yield 990 ties"));
            }
            Some(
                json!({"wins": counts.wins, "ties": counts.ties, "losses": counts.losses, "equity": counts.equity()}),
            )
        } else {
            None
        };
        rows.push(json!({
            "case": label,
            "street": street,
            "canonical": input.canonical().as_bytes(),
            "features": values,
            "bucket": assigned.bucket,
            "squared_distance": assigned.distance,
            "next_squared_distance": assigned.next_distance,
            "suit_orbit_cases": orbit_cases,
            "royal_flush_board_counts": tie_counts,
        }));
    }
    Ok(rows)
}
