use std::{
    error::Error,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use clap::{Args, Parser, Subcommand, ValueEnum};
use rinnegan_abstraction::artifact::{ArtifactSpec, VerifiedArtifact};
use rinnegan_arena::{
    codec::{
        Blueprint, CacheStrategy, Encoding, IndexLayout, ReaderLimits, ReaderOptions,
        RuntimeBackend, RuntimeOptions,
    },
    export::{ExportOptions, audit, export},
    lookup::{VisibleQuery, benchmark, generate_corpus, play_detached, report_coverage},
};
use rinnegan_game::{RawRules, ValidatedRules};
use serde::Serialize;

mod compact_benchmark;
mod coverage_commands;
mod occupancy_commands;
mod paired_commands;
mod runtime_query_benchmark;
mod targeted_commands;

#[derive(Parser)]
#[command(about = "Independent read-only blueprint inference and verification")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum WireEncoding {
    F32,
    U8,
}

impl From<WireEncoding> for Encoding {
    fn from(value: WireEncoding) -> Self {
        match value {
            WireEncoding::F32 => Self::F32,
            WireEncoding::U8 => Self::U8,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum WireIndexLayout {
    Legacy,
    SharedChecksum,
    Relative32,
    Relative16,
}

impl From<WireIndexLayout> for IndexLayout {
    fn from(value: WireIndexLayout) -> Self {
        match value {
            WireIndexLayout::Legacy => Self::Legacy,
            WireIndexLayout::SharedChecksum => Self::SharedChecksum,
            WireIndexLayout::Relative32 => Self::Relative32,
            WireIndexLayout::Relative16 => Self::Relative16,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum WireRuntimeBackend {
    File,
    Resident,
    Mapped,
}
impl From<WireRuntimeBackend> for RuntimeBackend {
    fn from(value: WireRuntimeBackend) -> Self {
        match value {
            WireRuntimeBackend::File => Self::File,
            WireRuntimeBackend::Resident => Self::Resident,
            WireRuntimeBackend::Mapped => Self::Mapped,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum WireCacheStrategy {
    LinearFifo,
    WorkerLocal,
    ShardedShared,
}
impl From<WireCacheStrategy> for CacheStrategy {
    fn from(value: WireCacheStrategy) -> Self {
        match value {
            WireCacheStrategy::LinearFifo => Self::LinearFifo,
            WireCacheStrategy::WorkerLocal => Self::WorkerLocal,
            WireCacheStrategy::ShardedShared => Self::ShardedShared,
        }
    }
}

#[derive(Args, Clone)]
struct OpenArgs {
    #[arg(long)]
    blueprint: PathBuf,
    #[arg(long)]
    max_file_bytes: Option<u64>,
    #[arg(long)]
    max_rows: Option<u64>,
    #[arg(long)]
    index_bytes: Option<usize>,
    #[arg(long)]
    card_model_bytes: Option<usize>,
    #[arg(long)]
    scratch_bytes: Option<usize>,
    #[arg(long, value_enum, default_value = "legacy")]
    index_layout: WireIndexLayout,
    #[arg(long, default_value_t = 64)]
    block_rows: usize,
    #[arg(long, default_value_t = 0)]
    cache_mib: usize,
    #[arg(long, value_enum)]
    runtime_backend: Option<WireRuntimeBackend>,
    #[arg(long, value_enum)]
    cache_strategy: Option<WireCacheStrategy>,
    #[arg(long)]
    workers: Option<usize>,
    #[arg(long)]
    runtime_memory_bytes: Option<usize>,
    #[arg(long)]
    profile_locks: bool,
}

impl OpenArgs {
    fn open(&self) -> Result<Blueprint, Box<dyn Error>> {
        self.open_for_workers(1)
    }

    fn open_for_workers(&self, default_workers: usize) -> Result<Blueprint, Box<dyn Error>> {
        let mut limits = ReaderLimits::default();
        if let Some(value) = self.max_file_bytes {
            limits.max_file_bytes = value;
        }
        if let Some(value) = self.max_rows {
            limits.max_rows = value;
        }
        if let Some(value) = self.index_bytes {
            limits.index_bytes = value;
        }
        if let Some(value) = self.card_model_bytes {
            limits.card_model_bytes = value;
        }
        if let Some(value) = self.scratch_bytes {
            limits.scratch_bytes = value;
        }
        let reader = ReaderOptions {
            layout: self.index_layout.into(),
            block_rows: self.block_rows,
            cache_mib: self.cache_mib,
        };
        if self.runtime_backend.is_none()
            && self.cache_strategy.is_none()
            && self.runtime_memory_bytes.is_none()
        {
            let blueprint = Blueprint::open_with_options(&self.blueprint, limits, reader)?;
            blueprint.set_lock_profiling(self.profile_locks);
            return Ok(blueprint);
        }
        let blueprint = Blueprint::open_runtime(
            &self.blueprint,
            limits,
            RuntimeOptions {
                reader,
                backend: self
                    .runtime_backend
                    .unwrap_or(WireRuntimeBackend::File)
                    .into(),
                cache_strategy: self
                    .cache_strategy
                    .unwrap_or(WireCacheStrategy::LinearFifo)
                    .into(),
                workers: self.workers.unwrap_or(default_workers),
                memory_bytes: self.runtime_memory_bytes.unwrap_or(448 * 1024 * 1024),
            },
        )?;
        blueprint.set_lock_profiling(self.profile_locks);
        Ok(blueprint)
    }
}

#[derive(Args)]
struct Environment {
    #[command(flatten)]
    open: OpenArgs,
    #[arg(long)]
    rules: PathBuf,
    #[arg(long)]
    model: PathBuf,
    #[arg(long, default_value_t = 17)]
    model_seed: u64,
}

impl Environment {
    fn load(&self) -> Result<(Blueprint, ValidatedRules, VerifiedArtifact), Box<dyn Error>> {
        let blueprint = self.open.open()?;
        let rules = load_rules(&self.rules)?;
        let buckets = blueprint.metadata().buckets;
        let (training_count, held_out_count) = match buckets {
            [4, 4, 4] => (128, 32),
            [12, 12, 12] => (10_000, 2_000),
            _ => return Err("unsupported card artifact profile".into()),
        };
        let model_budget = blueprint
            .runtime_headroom_bytes()?
            .unwrap_or(blueprint.limits().card_model_bytes)
            .min(blueprint.limits().card_model_bytes);
        let model = VerifiedArtifact::load(
            &self.model,
            ArtifactSpec {
                seed: self.model_seed,
                buckets,
                training_count,
                held_out_count,
                card_budget_bytes: model_budget,
            },
        )?;
        Ok((blueprint, rules, model))
    }
}

#[derive(Subcommand)]
enum Command {
    SupplementalCorpus(coverage_commands::CorpusArgs),
    TargetedCorpus(targeted_commands::CorpusArgs),
    TargetedDiagnostics(targeted_commands::DiagnosticArgs),
    TargetedDealAudit(targeted_commands::DealAuditArgs),
    TargetedStatistics(targeted_commands::StatisticsArgs),
    OccupancyCorpus(occupancy_commands::CorpusArgs),
    OccupancyDiagnostics(occupancy_commands::DiagnosticArgs),
    OccupancyAudit(occupancy_commands::AuditArgs),
    OccupancyDecision(occupancy_commands::DecisionArgs),
    CoverageDiagnostics(coverage_commands::DiagnosticArgs),
    CoverageTransitions(coverage_commands::TransitionArgs),
    PairedValidate(paired_commands::StudyArgs),
    PairedExecute(paired_commands::StudyArgs),
    PairedResume(paired_commands::StudyArgs),
    PairedReplay(paired_commands::ReplayArgs),
    PairedAnalyze(paired_commands::StudyArgs),
    /// Validate every archived group checksum and reconstruct statistics without writing to the archive.
    PairedAudit(paired_commands::StudyArgs),
    PairedProbes(paired_commands::StudyArgs),
    PairedFitAttacker(paired_commands::StudyArgs),
    Export {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, value_enum, default_value = "f32")]
        encoding: WireEncoding,
        #[arg(long, value_delimiter = ',', num_args = 1..=3, required = true)]
        buckets: Vec<u16>,
        #[arg(long)]
        variant: String,
        #[arg(long)]
        variant_fingerprint: String,
        #[arg(long)]
        generation: String,
        #[arg(long)]
        expected_source_digest: Option<String>,
        #[arg(long, default_value_t = 65536)]
        buffer_bytes: usize,
    },
    Inspect(OpenArgs),
    CompactIndexBenchmark {
        #[command(flatten)]
        open: OpenArgs,
        #[arg(long, default_value_t = 10000)]
        queries: usize,
        #[arg(long, value_enum, default_value = "original")]
        trace: compact_benchmark::Trace,
        #[arg(long, default_value_t = 1)]
        batch_size: usize,
        #[arg(long)]
        skip_scan: bool,
    },
    RuntimeQueryBenchmark(runtime_query_benchmark::Args),
    /// Check every key, ordered action and raw f32 probability bit.
    ComparePolicy {
        #[command(flatten)]
        open: OpenArgs,
        #[arg(long)]
        reference: PathBuf,
    },
    Audit {
        #[command(flatten)]
        open: OpenArgs,
        #[arg(long)]
        source: PathBuf,
    },
    Lookup {
        #[command(flatten)]
        environment: Environment,
        #[arg(long)]
        query: PathBuf,
    },
    Detached {
        #[command(flatten)]
        environment: Environment,
        #[arg(long, default_value_t = 17)]
        seed: u64,
    },
    Corpus {
        #[arg(long)]
        rules: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, default_value_t = 1722)]
        seed: u64,
        #[arg(long, default_value_t = 64)]
        hands: u32,
    },
    Coverage {
        #[command(flatten)]
        environment: Environment,
        #[arg(long)]
        corpus: PathBuf,
    },
    Benchmark {
        #[command(flatten)]
        environment: Environment,
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, default_value_t = 10000)]
        timed_queries: usize,
    },
}

fn read_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, Box<dyn Error>> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() > max_bytes as u64 {
        return Err("input is not a regular file within the configured byte limit".into());
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err("input exceeds configured byte limit".into());
    }
    Ok(bytes)
}

fn load_rules(path: &Path) -> Result<ValidatedRules, Box<dyn Error>> {
    let bytes = read_bounded(path, 64 * 1024)?;
    let raw: RawRules = toml::from_str(std::str::from_utf8(&bytes)?)?;
    Ok(raw.validate()?)
}

fn emit(value: &impl Serialize) -> Result<(), Box<dyn Error>> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    writeln!(stdout)?;
    Ok(())
}

fn run(cli: Cli) -> Result<(), Box<dyn Error>> {
    match cli.command {
        Command::SupplementalCorpus(args) => coverage_commands::corpus(&args),
        Command::TargetedCorpus(args) => targeted_commands::corpus(&args),
        Command::TargetedDiagnostics(args) => targeted_commands::diagnostics(&args),
        Command::TargetedDealAudit(args) => targeted_commands::deal_audit(&args),
        Command::TargetedStatistics(args) => targeted_commands::statistics(&args),
        Command::OccupancyCorpus(args) => occupancy_commands::corpus(&args),
        Command::OccupancyDiagnostics(args) => occupancy_commands::diagnostics(&args),
        Command::OccupancyAudit(args) => occupancy_commands::audit(&args),
        Command::OccupancyDecision(args) => occupancy_commands::decision(&args),
        Command::CoverageDiagnostics(args) => coverage_commands::diagnostics(&args),
        Command::CoverageTransitions(args) => coverage_commands::compare(&args),
        Command::PairedValidate(args) => paired_commands::validate(&args),
        Command::PairedExecute(args) | Command::PairedResume(args) => {
            paired_commands::execute(&args)
        }
        Command::PairedReplay(args) => paired_commands::replay(&args),
        Command::PairedAnalyze(args) => paired_commands::analyze(&args, true),
        Command::PairedAudit(args) => paired_commands::analyze(&args, false),
        Command::PairedProbes(args) => paired_commands::probes(&args),
        Command::PairedFitAttacker(args) => paired_commands::fit_attacker(&args),
        Command::Export {
            source,
            output,
            encoding,
            buckets,
            variant,
            variant_fingerprint,
            generation,
            expected_source_digest,
            buffer_bytes,
        } => emit(&export(
            &source,
            &output,
            &ExportOptions {
                limits: ReaderLimits::default(),
                buckets: buckets
                    .try_into()
                    .map_err(|_| "expected three bucket counts")?,
                variant,
                variant_fingerprint,
                generation,
                encoding: encoding.into(),
                expected_source_digest,
                buffer_bytes,
            },
        )?),
        Command::CompactIndexBenchmark {
            open,
            queries,
            trace,
            batch_size,
            skip_scan,
        } => {
            let started = Instant::now();
            let workers = open.workers.unwrap_or(4);
            let b = open.open_for_workers(workers)?;
            emit(&compact_benchmark::benchmark(
                &b,
                started.elapsed(),
                compact_benchmark::BenchmarkOptions {
                    queries,
                    workers,
                    batch_size,
                    trace,
                    scan: !skip_scan,
                },
            )?)
        }
        Command::RuntimeQueryBenchmark(args) => runtime_query_benchmark::run(&args),
        Command::Inspect(open) => {
            let start = Instant::now();
            let blueprint = open.open()?;
            emit(&serde_json::json!({
                "metadata": blueprint.metadata(),
                "digest": blueprint.digest(),
                "index_bytes": blueprint.index_bytes(),
                "startup_nanos": start.elapsed().as_nanos(),
                "reader_memory": blueprint.memory_usage()?,
            }))
        }
        Command::ComparePolicy { open, reference } => {
            let candidate = open.open()?;
            let reference = Blueprint::open(&reference, *candidate.limits())?;
            reference.compare_f32_policy(&candidate)?;
            emit(&serde_json::json!({
                "schema": "f32-policy-equivalence-v1",
                "equivalent": true,
                "rows": reference.row_count(),
                "reference_digest": reference.digest(),
                "reference_metadata": reference.metadata(),
                "candidate_digest": candidate.digest(),
                "candidate_metadata": candidate.metadata(),
            }))
        }
        Command::Audit { open, source } => emit(&audit(&source, &open.open()?)?),
        Command::Lookup { environment, query } => {
            let (blueprint, rules, model) = environment.load()?;
            let bytes = read_bounded(&query, blueprint.limits().scratch_bytes)?;
            let query: VisibleQuery = serde_json::from_slice(&bytes)?;
            emit(&blueprint.lookup(&query, &rules, &model)?)
        }
        Command::Detached { environment, seed } => {
            let (blueprint, rules, model) = environment.load()?;
            emit(&play_detached(&blueprint, &rules, &model, seed)?)
        }
        Command::Corpus {
            rules,
            output,
            seed,
            hands,
        } => {
            let queries = generate_corpus(&load_rules(&rules)?, seed, hands)?;
            let parent = output
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let mut staged = tempfile::NamedTempFile::new_in(parent)?;
            serde_json::to_writer(staged.as_file_mut(), &queries)?;
            staged.as_file().sync_all()?;
            staged.persist(&output)?;
            emit(&serde_json::json!({"queries": queries.len(), "seed": seed, "hands": hands}))
        }
        Command::Coverage {
            environment,
            corpus,
        } => {
            let (blueprint, rules, model) = environment.load()?;
            let queries = read_corpus(&corpus)?;
            emit(&report_coverage(&blueprint, &rules, &model, &queries)?)
        }
        Command::Benchmark {
            environment,
            corpus,
            timed_queries,
        } => {
            let start = Instant::now();
            let (blueprint, rules, model) = environment.load()?;
            let startup_nanos = start.elapsed().as_nanos();
            let queries = read_corpus(&corpus)?;
            let report = benchmark(&blueprint, &rules, &model, &queries, timed_queries)?;
            emit(&serde_json::json!({
                "startup_nanos": startup_nanos,
                "index_bytes": blueprint.index_bytes(),
                "model_bytes": model.model_bytes(),
                "card_scratch_bytes": model.scratch_bytes(),
                "reader_memory": blueprint.memory_usage()?,
                "reader_statistics": blueprint.read_statistics()?,
                "report": report,
            }))
        }
    }
}

fn read_corpus(path: &Path) -> Result<Vec<VisibleQuery>, Box<dyn Error>> {
    Ok(serde_json::from_slice(&read_bounded(
        path,
        64 * 1024 * 1024,
    )?)?)
}

fn main() {
    if let Err(error) = run(Cli::parse()) {
        eprintln!("{error}");
        std::process::exit(2);
    }
}
