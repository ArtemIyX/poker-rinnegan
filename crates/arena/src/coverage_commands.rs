use std::{
    error::Error,
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use clap::{Args, ValueEnum};
use rinnegan_abstraction::artifact::VerifiedArtifact;
use rinnegan_arena::{
    Blueprint, VisibleQuery,
    coverage_progression::{
        self as progression, ANALYSIS_BYTES, ARENA_BYTES, Binding, CorpusStratum, Counts,
        DistinctKeys, HANDS_PER_STRATUM, PrefixAudit, SupplementalHand, VERSION, diagnose,
        supplemental_hand,
    },
    probes::{DIAGNOSTIC_HANDS, PotCategory, diagnostic_hand},
};
use rinnegan_game::ValidatedRules;
use serde::{
    Serialize,
    de::{DeserializeSeed, SeqAccess, Visitor},
};

#[derive(Args)]
pub(crate) struct CorpusArgs {
    #[arg(long)]
    rules: PathBuf,
    #[arg(long)]
    output: PathBuf,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Phase22,
    Phase23,
    Supplemental,
}

#[derive(Args)]
pub(crate) struct DiagnosticArgs {
    #[command(flatten)]
    environment: super::Environment,
    #[arg(long)]
    corpus: Option<PathBuf>,
    #[arg(long, value_enum)]
    format: Format,
    #[arg(long)]
    output: PathBuf,
    /// Collect bounded latency samples for full diagnostic queries.
    #[arg(long)]
    measure_latency: bool,
}

#[derive(Args)]
pub(crate) struct TransitionArgs {
    #[arg(long)]
    before: PathBuf,
    #[arg(long)]
    after: PathBuf,
}

fn stage(output: &Path) -> Result<tempfile::NamedTempFile, Box<dyn Error>> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(tempfile::NamedTempFile::new_in(parent)?)
}

fn line(writer: &mut impl Write, value: &impl Serialize) -> Result<(), Box<dyn Error>> {
    serde_json::to_writer(&mut *writer, value)?;
    writeln!(writer)?;
    Ok(())
}

pub(crate) fn corpus(args: &CorpusArgs) -> Result<(), Box<dyn Error>> {
    let rules = super::load_rules(&args.rules)?;
    let mut staged = stage(&args.output)?;
    let mut writer = BufWriter::new(staged.as_file_mut());
    let mut queries = 0;
    for stratum in CorpusStratum::ALL {
        for hand in 0..HANDS_PER_STRATUM {
            let record = supplemental_hand(&rules, stratum, hand)?;
            queries += record.queries.len();
            line(&mut writer, &record)?;
        }
    }
    writer.flush()?;
    drop(writer);
    staged.as_file().sync_all()?;
    staged.persist_noclobber(&args.output)?;
    super::emit(&serde_json::json!({
        "version": VERSION,
        "master_seed": progression::MASTER_SEED,
        "stratum_seeds": CorpusStratum::ALL.map(CorpusStratum::seed),
        "hands": 4 * HANDS_PER_STRATUM,
        "queries": queries,
    }))
}

const MAX_LATENCY_SAMPLES: usize = 100_000;
const LATENCY_RESERVE: usize = MAX_LATENCY_SAMPLES * size_of::<u64>();

#[derive(Default)]
struct Summary {
    total: Counts,
    by_street_seat: [[Counts; 6]; 4],
    by_stratum: [[[Counts; 6]; 4]; 4],
    by_achieved: [[[Counts; 6]; 4]; 4],
    by_pot_spr: [[[[Counts; 6]; 4]; 7]; 4],
    distinct: DistinctKeys,
    hands: [u64; 4],
    achieved: [[u64; 4]; 4],
    all_in: [u64; 4],
    early_termination: [u64; 4],
    prefix_audit: PrefixAudit,
    max_scratch: usize,
    lookup_elapsed: Duration,
    lookup_latencies: Option<Vec<u64>>,
    corpus_hasher: blake3::Hasher,
}

impl Summary {
    fn new(measure_latency: bool) -> Self {
        let mut summary = Self {
            lookup_latencies: measure_latency.then(|| Vec::with_capacity(MAX_LATENCY_SAMPLES)),
            ..Self::default()
        };
        summary.corpus_hasher.update(b"[");
        summary
    }

    fn hand(&mut self, hand: &SupplementalHand) {
        let stratum = hand.stratum as usize;
        self.hands[stratum] += 1;
        self.achieved[stratum][hand.achieved as usize] += 1;
        self.all_in[stratum] += u64::from(hand.all_in);
        self.early_termination[stratum] += u64::from(hand.early_termination);
    }

    fn record(
        &mut self,
        environment: &DiagnosticEnvironment,
        query: &VisibleQuery,
        stratum: Option<CorpusStratum>,
        achieved: Option<PotCategory>,
        output: &mut impl Write,
    ) -> Result<(), Box<dyn Error>> {
        let start = Instant::now();
        let (classification, key) = diagnose(
            &environment.blueprint,
            &environment.rules,
            &environment.model,
            query,
            self.total.attempts.try_into()?,
            stratum,
            achieved,
        )?;
        let elapsed = start.elapsed();
        self.lookup_elapsed += elapsed;
        if let Some(samples) = &mut self.lookup_latencies {
            if samples.len() == MAX_LATENCY_SAMPLES {
                return Err("diagnostic latency sample limit exceeded".into());
            }
            samples.push(elapsed.as_nanos().min(u128::from(u64::MAX)) as u64);
        }
        self.max_scratch = self.max_scratch.max(
            environment
                .blueprint
                .query_scratch_bytes(query.history.len(), &environment.model)?,
        );
        let street = classification.street;
        let seat = classification.seat;
        if self.total.attempts != 0 {
            self.corpus_hasher.update(b",");
        }
        self.corpus_hasher.update(&serde_json::to_vec(query)?);
        self.total.record(&classification)?;
        self.by_street_seat[street][seat].record(&classification)?;
        let pot = classification.pot_category as usize;
        let spr = classification
            .stack_pot_ratio
            .map_or(6, |ratio| ratio as usize);
        self.by_pot_spr[pot][spr][street][seat].record(&classification)?;
        self.distinct.record(&classification)?;
        if let Some(stratum) = stratum {
            self.by_stratum[stratum as usize][street][seat].record(&classification)?;
        }
        if let Some(achieved) = achieved {
            self.by_achieved[achieved as usize][street][seat].record(&classification)?;
        }
        self.prefix_audit.record(key, &classification);
        line(output, &classification)
    }
}

pub(crate) struct DiagnosticEnvironment {
    pub(crate) blueprint: Blueprint,
    pub(crate) rules: ValidatedRules,
    pub(crate) model: VerifiedArtifact,
}

impl DiagnosticEnvironment {
    pub(crate) fn load(environment: &super::Environment) -> Result<Self, Box<dyn Error>> {
        Self::load_with_reserve(environment, 0)
    }

    fn load_with_reserve(
        environment: &super::Environment,
        extra: usize,
    ) -> Result<Self, Box<dyn Error>> {
        // Reserve headroom for line decoding, analysis, and application overhead.
        // Existing inference limits can be tightened by callers.
        let mut open = environment.open.clone();
        let index = open.index_bytes.unwrap_or(256 * 1024 * 1024);
        let card = open.card_model_bytes.unwrap_or(128 * 1024 * 1024);
        let scratch = open.scratch_bytes.unwrap_or(16 * 1024 * 1024);
        if index
            .checked_add(card)
            .and_then(|n| n.checked_add(scratch))
            .and_then(|n| n.checked_add(open.cache_mib.checked_mul(1024 * 1024)?))
            .and_then(|n| n.checked_add(3 * ANALYSIS_BYTES))
            .and_then(|n| n.checked_add(extra))
            .is_none_or(|n| n > ARENA_BYTES)
        {
            return Err("diagnostic aggregate arena byte limit".into());
        }
        open.index_bytes = Some(index);
        open.card_model_bytes = Some(card);
        open.scratch_bytes = Some(scratch);
        let environment = super::Environment {
            open,
            rules: environment.rules.clone(),
            model: environment.model.clone(),
            model_seed: environment.model_seed,
        };
        let (blueprint, rules, model) = environment.load()?;
        blueprint.check_environment(&rules, &model)?;
        Ok(Self {
            blueprint,
            rules,
            model,
        })
    }
}

/// A JSON-array visitor streams the original corpus without retaining all its queries.
struct QueryArray<F>(F);

impl<'de, F> DeserializeSeed<'de> for QueryArray<F>
where
    F: FnMut(VisibleQuery) -> Result<(), Box<dyn Error>>,
{
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, F> Visitor<'de> for QueryArray<F>
where
    F: FnMut(VisibleQuery) -> Result<(), Box<dyn Error>>,
{
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a visible query array")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut array: A) -> Result<(), A::Error> {
        while let Some(query) = array.next_element::<VisibleQuery>()? {
            (self.0)(query).map_err(serde::de::Error::custom)?;
        }
        Ok(())
    }
}

pub(crate) fn read_phase22(
    path: &Path,
    record: impl FnMut(VisibleQuery) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > 64 * 1024 * 1024 {
        return Err("Phase 22 corpus exceeds input limit".into());
    }
    let mut deserializer = serde_json::Deserializer::from_reader(BufReader::new(file));
    QueryArray(record).deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(())
}

fn count_report(counts: &Counts) -> serde_json::Value {
    serde_json::json!({"counts": counts, "rates": counts.rates()})
}

fn street_seat_report(counts: &[[Counts; 6]; 4]) -> [[serde_json::Value; 6]; 4] {
    counts
        .each_ref()
        .map(|seats| seats.each_ref().map(count_report))
}

pub(crate) fn diagnostics(args: &DiagnosticArgs) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let latency_reserve = if args.measure_latency {
        LATENCY_RESERVE
    } else {
        0
    };
    let environment = DiagnosticEnvironment::load_with_reserve(&args.environment, latency_reserve)?;
    let startup_seconds = start.elapsed().as_secs_f64();
    let mut staged = stage(&args.output)?;
    let mut output = BufWriter::new(staged.as_file_mut());
    line(&mut output, &Binding::new(&environment.blueprint))?;
    let mut summary = Summary::new(args.measure_latency);
    let start = Instant::now();
    match args.format {
        Format::Phase22 => {
            let path = args.corpus.as_deref().ok_or("Phase 22 corpus required")?;
            read_phase22(path, |query| {
                summary.record(&environment, &query, None, None, &mut output)
            })?;
        }
        Format::Phase23 => {
            if args.corpus.is_some() {
                return Err("Phase 23 diagnostic corpus is generated from frozen streams".into());
            }
            for hand in 0..DIAGNOSTIC_HANDS {
                for query in diagnostic_hand(&environment.rules, hand)? {
                    summary.record(&environment, &query, None, None, &mut output)?;
                }
            }
        }
        Format::Supplemental => {
            let path = args
                .corpus
                .as_deref()
                .ok_or("supplemental corpus required")?;
            let mut reader = BufReader::new(File::open(path)?);
            let mut buffer = String::new();
            for stratum in CorpusStratum::ALL {
                for hand in 0..HANDS_PER_STRATUM {
                    let record: SupplementalHand =
                        progression::read_line(&mut reader, &mut buffer)?
                            .ok_or("incomplete supplemental corpus")?;
                    if record.stratum != stratum
                        || record.hand != hand
                        || record != supplemental_hand(&environment.rules, stratum, hand)?
                    {
                        return Err("supplemental corpus differs from frozen hand".into());
                    }
                    summary.hand(&record);
                    for query in &record.queries {
                        summary.record(
                            &environment,
                            query,
                            Some(stratum),
                            Some(record.achieved),
                            &mut output,
                        )?;
                    }
                }
            }
            if progression::read_line::<SupplementalHand>(&mut reader, &mut buffer)?.is_some() {
                return Err("unexpected supplemental corpus records".into());
            }
        }
    }
    if summary.total.attempts == 0 {
        return Err("empty corpus".into());
    }
    summary.corpus_hasher.update(b"]");
    let coverage_seconds = start.elapsed().as_secs_f64();
    let audit_start = Instant::now();
    let audited_queries = summary.prefix_audit.validate(&environment.blueprint)?;
    let latency = summary.lookup_latencies.as_mut().map(|samples| {
        samples.sort_unstable();
        let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
        serde_json::json!({
            "queries": samples.len(),
            "elapsed_seconds": summary.lookup_elapsed.as_secs_f64(),
            "queries_per_second": samples.len() as f64 / summary.lookup_elapsed.as_secs_f64(),
            "p50_ns": percentile(50), "p95_ns": percentile(95), "p99_ns": percentile(99),
        })
    });
    let distinct_key_bytes = summary.distinct.allocated_bytes();
    let distinct_keys = summary.distinct.finish()?;
    output.flush()?;
    drop(output);
    staged.as_file().sync_all()?;
    staged.persist_noclobber(&args.output)?;
    super::emit(&serde_json::json!({
        "version": VERSION,
        "diagnostic_only": true,
        "blueprint_digest": environment.blueprint.digest(),
        "artifact_bytes": environment.blueprint.file_bytes(),
        "row_count": environment.blueprint.row_count(),
        "index_bytes": environment.blueprint.index_bytes(),
        "reader_memory": environment.blueprint.memory_usage()?,
        "reader_statistics": environment.blueprint.read_statistics()?,
        "model_bytes": environment.model.model_bytes(),
        "query_scratch_bytes": summary.max_scratch,
        "analysis_reserved_bytes": 3 * ANALYSIS_BYTES + latency_reserve,
        "lookup_latency": latency,
        "distinct_key_bytes": distinct_key_bytes,
        "distinct_keys": distinct_keys,
        "variant": environment.blueprint.metadata().variant,
        "seed": environment.blueprint.metadata().source.identity.seed,
        "aggregate_limit_bytes": ARENA_BYTES,
        "startup_seconds": startup_seconds,
        "coverage_seconds": coverage_seconds,
        "lookup_seconds": summary.lookup_elapsed.as_secs_f64(),
        "queries_per_second": summary.total.attempts as f64 / coverage_seconds,
        "prefix_audit_seconds": audit_start.elapsed().as_secs_f64(),
        "prefix_audited_queries": audited_queries,
        "corpus_digest": summary.corpus_hasher.finalize().to_hex().to_string(),
        "total": count_report(&summary.total),
        "by_street_seat": street_seat_report(&summary.by_street_seat),
        "by_stratum": summary.by_stratum.each_ref().map(street_seat_report),
        "by_achieved": summary.by_achieved.each_ref().map(street_seat_report),
        "pot_order": ["unopened", "limped", "single_raised", "multi_raised"],
        "spr_order": ["below_one", "one_to_three", "three_to_six", "six_to_twelve", "twelve_or_more", "undefined", "unavailable"],
        "by_pot_spr": summary.by_pot_spr.each_ref().map(|ratios| ratios.each_ref().map(street_seat_report)),
        "hands_by_stratum": summary.hands,
        "achieved_by_stratum": summary.achieved,
        "all_in_by_stratum": summary.all_in,
        "early_termination_by_stratum": summary.early_termination,
    }))
}

pub(crate) fn compare(args: &TransitionArgs) -> Result<(), Box<dyn Error>> {
    super::emit(&progression::transitions(
        BufReader::new(File::open(&args.before)?),
        BufReader::new(File::open(&args.after)?),
    )?)
}
