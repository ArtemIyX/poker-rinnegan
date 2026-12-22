//! Bounded streaming parity and deterministic reader workloads for Milestone 18.5.
use std::{
    hint::black_box,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

use rinnegan_arena::codec::{
    Blueprint, BlueprintError, BlueprintRow, EncodedProbabilities, WORKER_STACK_BYTES,
    WorkerSession,
};
use rinnegan_store::policy::{write_actions, write_key};
use serde_json::{Value, json};

const MAX_QUERIES: usize = 100_000;
const SEED: u64 = 17;

#[derive(Clone, Copy, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Trace {
    Original,
    Heldout,
    Mixed,
}

impl Trace {
    fn seed(self) -> u64 {
        match self {
            Self::Original => SEED,
            Self::Heldout => 186001,
            Self::Mixed => 186002,
        }
    }
}

pub struct BenchmarkOptions {
    pub queries: usize,
    pub workers: usize,
    pub batch_size: usize,
    pub trace: Trace,
    pub scan: bool,
}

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

fn indices(kind: &str, queries: usize, rows: usize, seed: u64) -> Vec<usize> {
    let mut rng = seed;
    (0..queries)
        .map(|ordinal| match kind {
            "sequential" => ordinal % rows,
            "repeated" => ordinal % rows.min(64),
            "mixed" if ordinal % 5 != 0 => (next_random(&mut rng) % rows.min(64) as u64) as usize,
            _ => (next_random(&mut rng) % rows as u64) as usize,
        })
        .collect()
}

fn lookup_sample(
    worker: &mut WorkerSession<'_>,
    requests: &[usize],
    batch_size: usize,
) -> Result<Vec<u64>, BlueprintError> {
    let mut latencies = Vec::with_capacity(requests.len());
    for batch in requests.chunks(batch_size) {
        let before = Instant::now();
        if batch.len() == 1 {
            black_box(worker.row_at(batch[0])?);
        } else {
            for row in worker.rows_at(batch)? {
                black_box(row?);
            }
        }
        let latency = before.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        latencies.extend(std::iter::repeat_n(latency, batch.len()));
    }
    Ok(latencies)
}

fn verify_requests(
    blueprint: &Blueprint,
    requests: impl IntoIterator<Item = usize>,
) -> Result<String, BlueprintError> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rinnegan-runtime-row-trace-v1\0");
    let mut worker = blueprint.worker()?;
    for index in requests {
        hasher.update(&(index as u64).to_le_bytes());
        hash_row(&mut hasher, &worker.row_at(index)?)?;
    }
    Ok(hasher.finalize().to_hex().to_string())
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
    options: BenchmarkOptions,
) -> Result<Value, BlueprintError> {
    let BenchmarkOptions {
        queries,
        workers,
        batch_size,
        trace,
        scan,
    } = options;
    if !(workers..=MAX_QUERIES).contains(&queries)
        || blueprint.row_count() == 0
        || !(1..=32).contains(&workers)
        || ![1, 8, 32, 128].contains(&batch_size)
    {
        return Err(BlueprintError::Invalid(
            "benchmark query count or empty blueprint",
        ));
    }
    if let Some(headroom) = blueprint.runtime_headroom_bytes()? {
        let buffer_bytes = queries * (7 * size_of::<usize>() + 2 * size_of::<u64>());
        if buffer_bytes > headroom {
            return Err(BlueprintError::Capacity("runtime benchmark buffers"));
        }
    }
    let initial_statistics = blueprint.read_statistics()?;
    let initial_memory = blueprint.memory_usage()?;
    let started = Instant::now();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rinnegan-compact-index-row-stream-v1\0");
    let mut hash_error = None;
    if scan {
        blueprint.scan_rows(|row| {
            if hash_error.is_none() {
                hash_error = hash_row(&mut hasher, row).err();
            }
        })?;
    }
    if let Some(error) = hash_error {
        return Err(error);
    }
    let scan_elapsed = started.elapsed();
    let scan_statistics = blueprint.read_statistics()?;
    let mut workloads = serde_json::Map::new();
    let random_kind = if matches!(trace, Trace::Mixed) {
        "mixed"
    } else {
        "random"
    };
    let mut single_traces = Vec::new();
    for kind in ["random", "repeated", "sequential"] {
        let request_kind = if kind == "random" { random_kind } else { kind };
        let requests = indices(request_kind, queries, blueprint.row_count(), trace.seed());
        let before = blueprint.read_statistics()?;
        let mut worker = blueprint.worker()?;
        let started = Instant::now();
        let latencies = lookup_sample(&mut worker, &requests, batch_size)?;
        let elapsed = started.elapsed();
        drop(worker);
        single_traces.push((kind, requests));
        workloads.insert(
            kind.to_owned(),
            json!({
                "timing": timing(latencies, elapsed), "before_statistics": before,
                "after_statistics": blueprint.read_statistics()?,
            }),
        );
    }
    let mut concurrent_requests = Vec::new();
    let combined = indices(random_kind, queries, blueprint.row_count(), trace.seed());
    let mut offset = 0;
    for lane in 0..workers {
        let count = queries / workers + usize::from(lane < queries % workers);
        concurrent_requests.push(if matches!(trace, Trace::Original) {
            indices("random", count, blueprint.row_count(), SEED + lane as u64)
        } else {
            combined[offset..offset + count].to_vec()
        });
        offset += count;
    }
    let before = blueprint.read_statistics()?;
    let sessions = (0..workers)
        .map(|_| blueprint.worker())
        .collect::<Result<Vec<_>, _>>()?;
    let (latencies, elapsed, service) = thread::scope(|scope| {
        let start = Arc::new((Mutex::new(false), Condvar::new()));
        let mut threads = Vec::with_capacity(workers);
        let mut starters = Vec::with_capacity(workers);
        for (mut session, requests) in sessions.into_iter().zip(&concurrent_requests) {
            let start = start.clone();
            let (start_tx, start_rx) = std::sync::mpsc::channel::<()>();
            starters.push(start_tx);
            threads.push(
                thread::Builder::new()
                    .stack_size(WORKER_STACK_BYTES)
                    .spawn_scoped(scope, move || {
                        start_rx.recv().map_err(|_| {
                            BlueprintError::Invalid("benchmark worker start cancelled")
                        })?;
                        let ready = start
                            .0
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        drop(
                            start
                                .1
                                .wait_while(ready, |ready| !*ready)
                                .unwrap_or_else(std::sync::PoisonError::into_inner),
                        );
                        let before = Instant::now();
                        let samples = lookup_sample(&mut session, requests, batch_size)?;
                        Ok::<_, BlueprintError>((samples, before.elapsed(), session.statistics()))
                    })?,
            );
        }
        let started = Instant::now();
        let mut start_failed = false;
        for starter in starters {
            start_failed |= starter.send(()).is_err();
        }
        *start
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        start.1.notify_all();
        if start_failed {
            return Err(BlueprintError::Invalid("benchmark worker start failed"));
        }
        let mut latencies = Vec::with_capacity(queries);
        let mut service = Vec::new();
        for worker in threads {
            let (worker_latencies, elapsed, statistics) = worker
                .join()
                .map_err(|_| BlueprintError::Invalid("benchmark worker panic"))??;
            service.push(json!({"requests": worker_latencies.len(), "elapsed_seconds": elapsed.as_secs_f64(), "statistics": statistics}));
            latencies.extend(worker_latencies);
        }
        Ok::<_, BlueprintError>((latencies, started.elapsed(), service))
    })?;
    workloads.insert(
        "concurrent".to_owned(),
        json!({
            "timing": timing(latencies, elapsed), "before_statistics": before,
            "after_statistics": blueprint.read_statistics()?,
            "threads": workers, "worker_service": service,
        }),
    );
    let final_memory = blueprint.memory_usage()?;
    // Independently verify the same request traces after clean timing.
    for (kind, requests) in single_traces {
        workloads[kind]["query_stream_digest"] = json!(verify_requests(blueprint, requests)?);
    }
    workloads["concurrent"]["query_stream_digest"] = json!(verify_requests(
        blueprint,
        concurrent_requests.into_iter().flatten()
    )?);
    Ok(json!({
        "blueprint_digest": blueprint.digest(),
        "rows": blueprint.row_count(),
        "opening_seconds": opening.as_secs_f64(),
        "row_stream_digest": scan.then(|| hasher.finalize().to_hex().to_string()),
        "initial_memory": initial_memory,
        "final_memory": final_memory,
        "initial_statistics": initial_statistics,
        "strict_scan": {
            "rows": if scan { blueprint.row_count() } else { 0 }, "elapsed_seconds": scan_elapsed.as_secs_f64(),
            "before_statistics": initial_statistics, "after_statistics": scan_statistics,
        },
        "workloads": workloads,
        "seed": trace.seed(), "trace": trace, "batch_size": batch_size,
        "runtime_options": blueprint.runtime_options(),
        "latency_buffer_upper_bytes": queries * size_of::<u64>() * 2,
        "request_buffer_upper_bytes": queries * size_of::<usize>() * 5,
    }))
}
