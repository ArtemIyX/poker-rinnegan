//! Production action-distribution replay, independent of historical coverage diagnostics.
use std::{error::Error, fs::File, io::BufReader, path::PathBuf, time::Instant};

use clap::ValueEnum;
use rinnegan_arena::{
    branch_occupancy::Batch,
    coverage_progression::{CorpusStratum, SupplementalHand, read_line},
    lookup::{CoverageCounts, LookupError, replay_memory, replay_stream},
    probes::{DIAGNOSTIC_HANDS, diagnostic_hand},
};
use serde_json::json;

#[derive(Clone, Copy, ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum Format {
    Phase22,
    Phase23,
    Supplemental,
    Array,
    Holdout1,
    Holdout2,
}

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    environment: super::Environment,
    #[arg(long, value_enum)]
    format: Format,
    #[arg(long)]
    corpus: Option<PathBuf>,
    #[arg(long, default_value_t = 1)]
    batch_size: usize,
}

const MAX_SAMPLES: usize = 100_000;

pub(crate) fn run(args: &Args) -> Result<(), Box<dyn Error>> {
    let opening = Instant::now();
    let (blueprint, rules, model) = args.environment.load()?;
    blueprint.check_environment(&rules, &model)?;
    let opening_seconds = opening.elapsed().as_secs_f64();
    let workers = args.environment.open.workers.unwrap_or(1);
    let mut counts = CoverageCounts::default();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rinnegan-runtime-visible-query-v1\0");
    let reserve = replay_memory(&blueprint, &model, workers, args.batch_size)?;
    let input_reserve = match args.format {
        Format::Phase22 | Format::Array => 64 * 1024 * 1024,
        Format::Phase23 => 1024 * 1024,
        _ => rinnegan_arena::coverage_progression::MAX_LINE_BYTES,
    };
    if blueprint.runtime_headroom_bytes()?.is_some_and(|headroom| {
        reserve
            .reserved_bytes
            .checked_add(input_reserve + MAX_SAMPLES * size_of::<u64>())
            .is_none_or(|bytes| bytes > headroom)
    }) {
        return Err(LookupError::Capacity.into());
    }
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(MAX_SAMPLES)
        .map_err(|_| LookupError::Capacity)?;
    let initial_statistics = blueprint.read_statistics()?;
    let overall = Instant::now();
    let stats = replay_stream::<Box<dyn Error>>(
        &blueprint,
        &rules,
        &model,
        workers,
        args.batch_size,
        |submit| {
            match args.format {
                Format::Phase22 | Format::Array => {
                    let corpus = args.corpus.as_deref().ok_or("query corpus required")?;
                    super::coverage_commands::read_phase22(corpus, submit)?;
                }
                Format::Phase23 => {
                    if args.corpus.is_some() {
                        return Err("Phase 23 corpus is generated from frozen streams".into());
                    }
                    for hand in 0..DIAGNOSTIC_HANDS {
                        for query in diagnostic_hand(&rules, hand)? {
                            submit(query)?;
                        }
                    }
                }
                Format::Supplemental | Format::Holdout1 | Format::Holdout2 => {
                    let corpus = args
                        .corpus
                        .as_deref()
                        .ok_or("supplemental corpus required")?;
                    let batch = match args.format {
                        Format::Holdout1 => Batch::Holdout1,
                        Format::Holdout2 => Batch::Holdout2,
                        _ => Batch::Discovery,
                    };
                    // The qualification driver may use either held-out corpus via a dedicated format.
                    let (_, _, hands) = batch.configuration();
                    let mut reader = BufReader::new(File::open(corpus)?);
                    let mut buffer = String::new();
                    for stratum in CorpusStratum::ALL {
                        for hand in 0..hands {
                            let record: SupplementalHand =
                                read_line(&mut reader, &mut buffer)?.ok_or("incomplete corpus")?;
                            if record != batch.hand(&rules, stratum, hand)? {
                                return Err("corpus differs from frozen hand".into());
                            }
                            for query in record.queries {
                                submit(query)?;
                            }
                        }
                    }
                    if read_line::<SupplementalHand>(&mut reader, &mut buffer)?.is_some() {
                        return Err("unexpected corpus records".into());
                    }
                }
            }
            Ok(())
        },
        |request_id, result, latency_ns| {
            if samples.len() == MAX_SAMPLES {
                return Err(LookupError::Capacity.into());
            }
            // Hash outputs outside the measured dispatch/completion interval.
            hasher.update(&(request_id as u64).to_le_bytes());
            match &result {
                Ok(lookup) => {
                    hasher.update(&[0]);
                    hasher.update(&serde_json::to_vec(lookup)?);
                }
                Err(error) => {
                    hasher.update(&[1]);
                    hasher.update(error.to_string().as_bytes());
                }
            }
            counts.record(&result);
            samples.push(latency_ns);
            Ok(())
        },
    )?;
    if samples.is_empty() {
        return Err("empty query corpus".into());
    }
    let overall_seconds = overall.elapsed().as_secs_f64();
    samples.sort_unstable();
    let count = samples.len();
    let percentile = |p: usize| samples[(count * p).div_ceil(100) - 1];
    super::emit(&json!({
        "blueprint_digest": blueprint.digest(), "format": args.format,
        "opening_seconds": opening_seconds, "overall_seconds": overall_seconds,
        "workers": workers, "batch_size": args.batch_size,
        "query_stream_digest": hasher.finalize().to_hex().to_string(),
        "counts": counts, "timing": {
            "queries": count, "elapsed_seconds": stats.elapsed_seconds,
            "queries_per_second": count as f64 / stats.elapsed_seconds,
            "p50_ns": percentile(50), "p95_ns": percentile(95), "p99_ns": percentile(99),
        },
        "worker_service": stats.workers, "replay_memory": stats.memory,
        "runtime_options": blueprint.runtime_options(),
        "profile_locks": args.environment.open.profile_locks,
        "reader_memory": blueprint.memory_usage()?,
        "initial_statistics": initial_statistics,
        "reader_statistics": blueprint.read_statistics()?,
        "model_bytes": model.model_bytes(), "card_scratch_bytes": model.scratch_bytes(),
        "latency_buffer_bytes": samples.capacity() * size_of::<u64>(),
        "input_reserved_bytes": input_reserve,
        "max_inflight_queries": workers * args.batch_size,
    }))
}
