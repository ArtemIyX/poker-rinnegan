//! Bounded streaming parity and deterministic reader workloads for Milestone 18.5.
use std::{
    hint::black_box,
    thread,
    time::{Duration, Instant},
};

use rinnegan_arena::codec::{Blueprint, BlueprintError, BlueprintRow, EncodedProbabilities};
use rinnegan_store::policy::{write_actions, write_key};
use serde_json::{Value, json};

const MAX_QUERIES: usize = 100_000;
const CONCURRENCY: usize = 4;
const SEED: u64 = 17;

fn hash_row(hasher: &mut blake3::Hasher, row: &BlueprintRow) -> Result<(), BlueprintError> {
    let mut bytes = Vec::new();
    write_key(&mut bytes, &row.key)?;
    write_actions(&mut bytes, &row.actions)?;
    hasher.update(&bytes);
    hasher.update(&[u8::from(row.undefined_average)]);
    match &row.probabilities {
        EncodedProbabilities::F32(values) => {
            hasher.update(&[0]);
            for value in values {
                hasher.update(&value.to_bits().to_le_bytes());
            }
        }
        EncodedProbabilities::U8(values) => {
            hasher.update(&[1]);
            hasher.update(values);
        }
    }
    Ok(())
}

fn next_random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

fn row_index(kind: &str, ordinal: usize, rows: usize, rng: &mut u64) -> usize {
    match kind {
        "sequential" => ordinal % rows,
        "repeated" => ordinal % rows.min(64),
        _ => (next_random(rng) % rows as u64) as usize,
    }
}

fn lookup_sample(
    blueprint: &Blueprint,
    kind: &str,
    queries: usize,
    seed: u64,
) -> Result<Vec<u64>, BlueprintError> {
    let mut rng = seed;
    let mut latencies = Vec::with_capacity(queries);
    for ordinal in 0..queries {
        let index = row_index(kind, ordinal, blueprint.row_count(), &mut rng);
        let before = Instant::now();
        black_box(blueprint.row_at(index)?);
        latencies.push(before.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
    }
    Ok(latencies)
}

fn timing(mut latencies: Vec<u64>, elapsed: Duration) -> Value {
    latencies.sort_unstable();
    let count = latencies.len();
    let percentile = |p: usize| latencies[(count * p).div_ceil(100) - 1];
    json!({
        "queries": count, "elapsed_seconds": elapsed.as_secs_f64(),
        "queries_per_second": count as f64 / elapsed.as_secs_f64(),
        "p50_ns": percentile(50), "p95_ns": percentile(95), "p99_ns": percentile(99),
    })
}

pub fn benchmark(
    blueprint: &Blueprint,
    opening: Duration,
    queries: usize,
) -> Result<Value, BlueprintError> {
    if !(CONCURRENCY..=MAX_QUERIES).contains(&queries) || blueprint.row_count() == 0 {
        return Err(BlueprintError::Invalid(
            "benchmark query count or empty blueprint",
        ));
    }
    let initial_statistics = blueprint.read_statistics()?;
    let initial_memory = blueprint.memory_usage()?;
    let started = Instant::now();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rinnegan-compact-index-row-stream-v1\0");
    let mut hash_error = None;
    blueprint.scan_rows(|row| {
        if hash_error.is_none() {
            hash_error = hash_row(&mut hasher, row).err();
        }
    })?;
    if let Some(error) = hash_error {
        return Err(error);
    }
    let scan_elapsed = started.elapsed();
    let scan_statistics = blueprint.read_statistics()?;
    let mut workloads = serde_json::Map::new();
    for kind in ["random", "repeated", "sequential"] {
        let before = blueprint.read_statistics()?;
        let started = Instant::now();
        let latencies = lookup_sample(blueprint, kind, queries, SEED)?;
        let elapsed = started.elapsed();
        workloads.insert(
            kind.to_owned(),
            json!({
                "timing": timing(latencies, elapsed), "before_statistics": before,
                "after_statistics": blueprint.read_statistics()?,
            }),
        );
    }
    let before = blueprint.read_statistics()?;
    let started = Instant::now();
    let latencies = thread::scope(|scope| {
        let mut threads = Vec::with_capacity(CONCURRENCY);
        for lane in 0..CONCURRENCY {
            let count = queries / CONCURRENCY + usize::from(lane < queries % CONCURRENCY);
            threads.push(
                scope.spawn(move || lookup_sample(blueprint, "random", count, SEED + lane as u64)),
            );
        }
        let mut latencies = Vec::with_capacity(queries);
        for worker in threads {
            let worker_latencies = worker
                .join()
                .map_err(|_| BlueprintError::Invalid("benchmark worker panic"))??;
            latencies.extend(worker_latencies);
        }
        Ok::<_, BlueprintError>(latencies)
    })?;
    workloads.insert(
        "concurrent".to_owned(),
        json!({
            "timing": timing(latencies, started.elapsed()), "before_statistics": before,
            "after_statistics": blueprint.read_statistics()?,
            "threads": CONCURRENCY,
        }),
    );
    Ok(json!({
        "blueprint_digest": blueprint.digest(),
        "rows": blueprint.row_count(),
        "opening_seconds": opening.as_secs_f64(),
        "row_stream_digest": hasher.finalize().to_hex().to_string(),
        "initial_memory": initial_memory,
        "final_memory": blueprint.memory_usage()?,
        "initial_statistics": initial_statistics,
        "strict_scan": {
            "rows": blueprint.row_count(), "elapsed_seconds": scan_elapsed.as_secs_f64(),
            "before_statistics": initial_statistics, "after_statistics": scan_statistics,
        },
        "workloads": workloads,
        "seed": SEED,
        "latency_buffer_upper_bytes": queries * size_of::<u64>() * 2,
    }))
}
