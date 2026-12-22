use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use clap::{Args, ValueEnum};
use rinnegan_arena::{
    Blueprint, ReaderLimits,
    branch_occupancy::{self as occupancy, Batch, DecisionEvidence, HandReceipt, QueryReceipt},
    coverage_progression::{
        self as progression, Binding, Classification, CorpusStratum, Counts, SupplementalHand,
    },
    probes::Category,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::coverage_commands::DiagnosticEnvironment;

#[derive(Clone, Copy, ValueEnum)]
enum BatchArg {
    Discovery,
    Holdout1,
    Holdout2,
}

impl From<BatchArg> for Batch {
    fn from(value: BatchArg) -> Self {
        match value {
            BatchArg::Discovery => Self::Discovery,
            BatchArg::Holdout1 => Self::Holdout1,
            BatchArg::Holdout2 => Self::Holdout2,
        }
    }
}

#[derive(Args)]
pub(crate) struct CorpusArgs {
    #[arg(long)]
    rules: PathBuf,
    #[arg(long, value_enum)]
    batch: BatchArg,
    #[arg(long)]
    output: PathBuf,
}

#[derive(Args)]
pub(crate) struct DiagnosticArgs {
    #[command(flatten)]
    environment: super::Environment,
    #[arg(long, value_enum)]
    batch: BatchArg,
    #[arg(long)]
    corpus: PathBuf,
    #[arg(long)]
    protocol_sha256: String,
    #[arg(long)]
    reference: Option<PathBuf>,
    #[arg(long)]
    audit_branches: Option<PathBuf>,
    #[arg(long)]
    output: PathBuf,
}

#[derive(Args)]
pub(crate) struct AuditArgs {
    #[arg(long)]
    blueprint: PathBuf,
    #[arg(long)]
    receipts: PathBuf,
    #[arg(long)]
    branches: PathBuf,
    #[arg(long)]
    output: PathBuf,
}

#[derive(Args)]
pub(crate) struct DecisionArgs {
    #[arg(long)]
    evidence: PathBuf,
}

fn line(writer: &mut impl Write, value: &impl Serialize) -> Result<(), Box<dyn Error>> {
    serde_json::to_writer(&mut *writer, value)?;
    writeln!(writer)?;
    Ok(())
}

fn file_digest(path: &Path) -> Result<String, Box<dyn Error>> {
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err("expected regular file".into());
    }
    let mut hash = blake3::Hasher::new();
    let mut bytes = [0; 65536];
    loop {
        let n = file.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Ok(hash.finalize().to_hex().to_string())
}

fn stage(path: &Path) -> Result<tempfile::NamedTempFile, Box<dyn Error>> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(tempfile::NamedTempFile::new_in(parent)?)
}

fn publish(path: &Path, value: &impl Serialize) -> Result<(), Box<dyn Error>> {
    let mut staged = stage(path)?;
    line(staged.as_file_mut(), value)?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(path)?;
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, Box<dyn Error>> {
    let file = File::open(path)?;
    if file.metadata()?.len() > progression::MAX_LINE_BYTES as u64 {
        return Err("occupancy metadata exceeds size cap".into());
    }
    Ok(serde_json::from_reader(BufReader::new(file))?)
}

fn stratum_name(stratum: CorpusStratum) -> &'static str {
    match stratum {
        CorpusStratum::Limped => "limped",
        CorpusStratum::SingleRaised => "single_raised",
        CorpusStratum::MultiRaised => "multi_raised",
        CorpusStratum::PassiveCheckDown => "passive_check_down",
    }
}

pub(crate) fn corpus(args: &CorpusArgs) -> Result<(), Box<dyn Error>> {
    let rules = super::load_rules(&args.rules)?;
    let batch = Batch::from(args.batch);
    let (domain, seed, hands) = batch.configuration();
    let mut staged = stage(&args.output)?;
    let mut output = BufWriter::new(staged.as_file_mut());
    let mut queries = 0;
    for stratum in CorpusStratum::ALL {
        for hand in 0..hands {
            let record = batch.hand(&rules, stratum, hand)?;
            queries += record.queries.len();
            line(&mut output, &record)?;
        }
    }
    output.flush()?;
    drop(output);
    staged.as_file().sync_all()?;
    staged.persist_noclobber(&args.output)?;
    super::emit(&serde_json::json!({
        "version": occupancy::VERSION, "batch": batch, "domain": domain, "seed": seed,
        "hands": 4 * hands, "queries": queries,
        "corpus_blake3": file_digest(&args.output)?,
    }))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShardBinding {
    version: String,
    batch: Batch,
    protocol_sha256: String,
    corpus_blake3: String,
    blueprint_digest: String,
    binding: Binding,
    stratum: CorpusStratum,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    binding: ShardBinding,
    digest: String,
    bytes: u64,
    hands: u64,
    lookup_seconds: f64,
}

fn validate_completion(
    path: &Path,
    complete_path: &Path,
    binding: &ShardBinding,
) -> Result<Completion, Box<dyn Error>> {
    let complete: Completion = read_json(complete_path)?;
    if &complete.binding != binding
        || fs::metadata(path)?.len() != complete.bytes
        || file_digest(path)? != complete.digest
        || complete.hands != binding.batch.configuration().2
        || !complete.lookup_seconds.is_finite()
        || complete.lookup_seconds < 0.0
    {
        return Err("occupancy resume binding or shard checksum mismatch".into());
    }
    Ok(complete)
}

fn read_branches(path: Option<&Path>) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let Some(path) = path else {
        return Ok(BTreeSet::new());
    };
    let entries: Vec<String> = read_json(path)?;
    if entries.len() > 128 {
        return Err("occupancy audit branch count exceeds cap".into());
    }
    let mut branches = BTreeSet::new();
    for entry in entries {
        if occupancy::decode_path(&entry)?.is_empty() || !branches.insert(entry) {
            return Err("empty or duplicate selected branch".into());
        }
    }
    Ok(branches)
}

struct Samples {
    query_indices: BTreeSet<usize>,
    receipts: Vec<QueryReceipt>,
    selected: BTreeSet<String>,
    seen_selected: BTreeSet<String>,
    cells: BTreeMap<(u8, usize), usize>,
    initial: usize,
    bytes: usize,
}

impl Samples {
    fn new(selected: BTreeSet<String>) -> Self {
        Self {
            query_indices: BTreeSet::new(),
            receipts: Vec::new(),
            selected,
            seen_selected: BTreeSet::new(),
            cells: BTreeMap::new(),
            initial: 0,
            bytes: 0,
        }
    }

    fn record(&mut self, receipt: &QueryReceipt) -> Result<(), Box<dyn Error>> {
        if receipt.key.is_none() {
            return Ok(());
        }
        let classification = &receipt.classification;
        let category = match classification.category {
            Category::Exact => 0,
            Category::UndefinedAverage => 1,
            Category::UnseenBucket => 2,
            Category::UnseenHistory if classification.missing_decision => 3,
            Category::UnseenHistory => 4,
            _ => return Err("unexpected keyed category".into()),
        };
        let count = self
            .cells
            .entry((category, classification.street))
            .or_default();
        let stratified = *count < 16;
        *count += usize::from(stratified);
        let initial = self.initial < 256;
        self.initial += usize::from(initial);
        let selected = receipt.branch.as_ref().is_some_and(|branch| {
            self.selected.contains(&branch.path_hex)
                && self.seen_selected.insert(branch.path_hex.clone())
        });
        if (stratified || initial || selected) && self.query_indices.insert(classification.index) {
            // Reserve conservatively for retained decoded receipts and their dynamic fields.
            self.bytes = self
                .bytes
                .checked_add(4 * serde_json::to_vec(receipt)?.len() + 1024)
                .ok_or("occupancy audit sample overflow")?;
            if self.bytes > 16 * 1024 * 1024 {
                return Err("occupancy audit sample byte cap".into());
            }
            self.receipts.push(receipt.clone());
        }
        Ok(())
    }

    fn finish(&self, blueprint: &Blueprint) -> Result<occupancy::AuditReport, Box<dyn Error>> {
        if self.receipts.len() < 256 || self.seen_selected != self.selected {
            return Err(
                "occupancy independent audit sample or selected branch evidence incomplete".into(),
            );
        }
        Ok(occupancy::audit(blueprint, &self.receipts)?)
    }
}

struct Summary {
    total: Counts,
    by_street_seat: [[Counts; 6]; 4],
    by_stratum: [[[Counts; 6]; 4]; 4],
    first_absent_by_query: [[u64; 4]; 4],
    hands: [u64; 4],
    corpus_hasher: blake3::Hasher,
    semantic_hasher: blake3::Hasher,
    samples: Samples,
    max_scratch: usize,
}

impl Summary {
    fn new(selected: BTreeSet<String>) -> Self {
        let mut corpus_hasher = blake3::Hasher::new();
        corpus_hasher.update(b"[");
        Self {
            total: Counts::default(),
            by_street_seat: Default::default(),
            by_stratum: Default::default(),
            first_absent_by_query: [[0; 4]; 4],
            hands: [0; 4],
            corpus_hasher,
            semantic_hasher: blake3::Hasher::new(),
            samples: Samples::new(selected),
            max_scratch: 0,
        }
    }

    fn record(
        &mut self,
        environment: &DiagnosticEnvironment,
        query: &rinnegan_arena::VisibleQuery,
        receipt: &QueryReceipt,
        stratum: CorpusStratum,
    ) -> Result<(), Box<dyn Error>> {
        let c = &receipt.classification;
        let bytes = serde_json::to_vec(query)?;
        if c.index != usize::try_from(self.total.attempts)?
            || c.query_digest != blake3::hash(&bytes).to_hex().as_str()
            || c.stratum != Some(stratum)
            || c.street > 3
            || c.seat > 5
            || c.category == Category::Invalid
            || c.category == Category::OffTree
            || c.category == Category::Incompatible
        {
            return Err("invalid or reordered occupancy query receipt".into());
        }
        if self.total.attempts != 0 {
            self.corpus_hasher.update(b",");
        }
        self.corpus_hasher.update(&bytes);
        self.semantic_hasher
            .update(&serde_json::to_vec(&c.semantic_key)?);
        self.semantic_hasher.update(b"\n");
        self.total.record(c)?;
        self.by_street_seat[c.street][c.seat].record(c)?;
        self.by_stratum[stratum as usize][c.street][c.seat].record(c)?;
        if let Some(branch) = &receipt.branch {
            self.first_absent_by_query[branch.street][c.street] += 1;
        }
        self.samples.record(receipt)?;
        self.max_scratch = self.max_scratch.max(
            environment
                .blueprint
                .query_scratch_bytes(query.history.len(), &environment.model)?,
        );
        Ok(())
    }
}

struct Reference {
    input: BufReader<File>,
    buffer: String,
}

impl Reference {
    fn load(path: &Path, blueprint: &Blueprint) -> Result<Self, Box<dyn Error>> {
        let mut input = BufReader::new(File::open(path)?);
        let mut buffer = String::new();
        let binding = progression::read_line::<Binding>(&mut input, &mut buffer)?
            .ok_or("empty archived query receipt")?;
        if binding != Binding::new(blueprint) {
            return Err("archived query binding mismatch".into());
        }
        Ok(Self { input, buffer })
    }

    fn next(&mut self) -> Result<Option<Classification>, Box<dyn Error>> {
        Ok(progression::read_line(&mut self.input, &mut self.buffer)?)
    }
}

fn compare_reference(
    reference: &mut Option<Reference>,
    receipt: &QueryReceipt,
    query: &rinnegan_arena::VisibleQuery,
    hand: &SupplementalHand,
    output: &Path,
    binding: &ShardBinding,
) -> Result<(), Box<dyn Error>> {
    if let Some(reference) = reference {
        let expected = reference.next()?;
        if expected.as_ref() != Some(&receipt.classification) {
            let failure = output.join("first-failure.json");
            if !failure.exists() {
                publish(
                    &failure,
                    &serde_json::json!({
                        "binding": binding, "stratum": hand.stratum, "hand": hand.hand,
                        "query": query, "expected": expected, "actual": receipt,
                    }),
                )?;
            }
            return Err(
                "occupancy baseline classification mismatch; see first-failure.json".into(),
            );
        }
    }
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
    if args.protocol_sha256.len() != 64
        || !args
            .protocol_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("invalid protocol SHA-256 binding".into());
    }
    let start = Instant::now();
    let environment = DiagnosticEnvironment::load(&args.environment)?;
    let startup_seconds = start.elapsed().as_secs_f64();
    let blueprint = &environment.blueprint;
    let batch = Batch::from(args.batch);
    let (_, _, hands) = batch.configuration();
    let corpus_blake3 = file_digest(&args.corpus)?;
    let mut reference = args
        .reference
        .as_ref()
        .map(|path| Reference::load(path, blueprint))
        .transpose()?;
    let mut input = BufReader::new(File::open(&args.corpus)?);
    let mut input_buffer = String::new();
    fs::create_dir_all(&args.output)?;
    let mut summary = Summary::new(read_branches(args.audit_branches.as_deref())?);
    let mut lookup_elapsed = Duration::ZERO;
    let mut resume_elapsed = Duration::ZERO;
    let mut resumed_shards = 0;
    for stratum in CorpusStratum::ALL {
        let name = stratum_name(stratum);
        let path = args.output.join(format!("{name}.jsonl"));
        let complete_path = args.output.join(format!("{name}.complete.json"));
        let binding = ShardBinding {
            version: occupancy::VERSION.into(),
            batch,
            protocol_sha256: args.protocol_sha256.clone(),
            corpus_blake3: corpus_blake3.clone(),
            blueprint_digest: blueprint.digest().into(),
            binding: Binding::new(blueprint),
            stratum,
        };
        let resume_start = Instant::now();
        let complete = if complete_path.exists() {
            Some(validate_completion(&path, &complete_path, &binding)?)
        } else {
            None
        };
        let mut shard_buffer = String::new();
        let mut existing = if complete.is_some() {
            let mut reader = BufReader::new(File::open(&path)?);
            if progression::read_line::<ShardBinding>(&mut reader, &mut shard_buffer)?.as_ref()
                != Some(&binding)
            {
                return Err("occupancy shard header mismatch".into());
            }
            resumed_shards += 1;
            Some(reader)
        } else {
            None
        };
        let mut staged = if existing.is_none() {
            Some(stage(&path)?)
        } else {
            None
        };
        let mut writer = staged
            .as_mut()
            .map(|file| BufWriter::new(file.as_file_mut()));
        if let Some(output) = &mut writer {
            line(output, &binding)?;
        }
        let mut shard_lookup = Duration::ZERO;
        for hand in 0..hands {
            let record: SupplementalHand = progression::read_line(&mut input, &mut input_buffer)?
                .ok_or("incomplete occupancy corpus")?;
            if record != batch.hand(&environment.rules, stratum, hand)? {
                return Err("occupancy corpus differs from frozen hand".into());
            }
            let receipt = if let Some(reader) = &mut existing {
                progression::read_line::<HandReceipt>(reader, &mut shard_buffer)?
                    .ok_or("incomplete occupancy hand receipt")?
            } else {
                let mut queries = Vec::with_capacity(record.queries.len());
                for (ordinal, query) in record.queries.iter().enumerate() {
                    let index = usize::try_from(summary.total.attempts)? + ordinal;
                    let lookup_start = Instant::now();
                    let actual = occupancy::diagnose(
                        blueprint,
                        &environment.rules,
                        &environment.model,
                        query,
                        index,
                        stratum,
                        record.achieved,
                    );
                    shard_lookup += lookup_start.elapsed();
                    let actual = match actual {
                        Ok(receipt) => receipt,
                        Err(error) => {
                            let failure = args.output.join("first-failure.json");
                            if !failure.exists() {
                                publish(
                                    &failure,
                                    &serde_json::json!({"binding": binding, "hand": hand, "query": query, "index": index, "error": error.to_string()}),
                                )?;
                            }
                            return Err(error.into());
                        }
                    };
                    compare_reference(
                        &mut reference,
                        &actual,
                        query,
                        &record,
                        &args.output,
                        &binding,
                    )?;
                    queries.push(actual);
                }
                HandReceipt {
                    hand,
                    stratum,
                    achieved: record.achieved,
                    all_in: record.all_in,
                    early_termination: record.early_termination,
                    queries,
                }
            };
            if receipt.hand != hand
                || receipt.stratum != stratum
                || receipt.achieved != record.achieved
                || receipt.all_in != record.all_in
                || receipt.early_termination != record.early_termination
                || receipt.queries.len() != record.queries.len()
            {
                return Err("occupancy hand receipt mismatch".into());
            }
            for (query, actual) in record.queries.iter().zip(&receipt.queries) {
                if existing.is_some() {
                    compare_reference(
                        &mut reference,
                        actual,
                        query,
                        &record,
                        &args.output,
                        &binding,
                    )?;
                }
                summary.record(&environment, query, actual, stratum)?;
            }
            summary.hands[stratum as usize] += 1;
            if let Some(output) = &mut writer {
                line(output, &receipt)?;
            }
        }
        if let Some(mut output) = writer.take() {
            output.flush()?;
        }
        drop(writer);
        if let Some(mut reader) = existing {
            if progression::read_line::<HandReceipt>(&mut reader, &mut shard_buffer)?.is_some() {
                return Err("unexpected resumed hand receipt".into());
            }
            resume_elapsed += resume_start.elapsed();
            lookup_elapsed +=
                Duration::from_secs_f64(complete.expect("checked complete").lookup_seconds);
        } else {
            let file = staged.expect("new shard is staged");
            file.as_file().sync_all()?;
            let digest = file_digest(file.path())?;
            if path.exists() {
                // Publication may have stopped between the atomic shard and its completion receipt.
                if file_digest(&path)? != digest {
                    return Err("interrupted shard reproduction differs".into());
                }
            } else {
                file.persist_noclobber(&path)?;
            }
            publish(
                &complete_path,
                &Completion {
                    binding,
                    digest,
                    bytes: fs::metadata(&path)?.len(),
                    hands,
                    lookup_seconds: shard_lookup.as_secs_f64(),
                },
            )?;
            lookup_elapsed += shard_lookup;
        }
    }
    if progression::read_line::<SupplementalHand>(&mut input, &mut input_buffer)?.is_some()
        || reference
            .as_mut()
            .map(Reference::next)
            .transpose()?
            .flatten()
            .is_some()
    {
        return Err("unexpected trailing corpus or archived queries".into());
    }
    if file_digest(&args.corpus)? != corpus_blake3 {
        return Err("occupancy corpus changed during replay".into());
    }
    summary.corpus_hasher.update(b"]");
    let audit_start = Instant::now();
    let report = summary.samples.finish(blueprint)?;
    let audit_seconds = audit_start.elapsed().as_secs_f64();
    let corpus_digest = summary.corpus_hasher.finalize().to_hex().to_string();
    let semantic_digest = summary.semantic_hasher.finalize().to_hex().to_string();
    let result = serde_json::json!({
        "version": occupancy::VERSION, "diagnostic_only": true, "batch": batch,
        "protocol_sha256": args.protocol_sha256, "blueprint_digest": blueprint.digest(),
        "corpus_blake3": corpus_blake3, "corpus_digest": corpus_digest, "semantic_digest": semantic_digest,
        "hands_by_stratum": summary.hands, "total": count_report(&summary.total),
        "by_street_seat": street_seat_report(&summary.by_street_seat),
        "by_stratum": summary.by_stratum.each_ref().map(street_seat_report),
        "first_absent_by_query": summary.first_absent_by_query,
        "row_count": blueprint.row_count(), "artifact_bytes": blueprint.file_bytes(),
        "index_bytes": blueprint.index_bytes(), "model_bytes": environment.model.model_bytes(),
        "reader_memory": blueprint.memory_usage()?, "reader_statistics": blueprint.read_statistics()?,
        "query_scratch_bytes": summary.max_scratch, "analysis_reserved_bytes": 3 * progression::ANALYSIS_BYTES,
        "aggregate_limit_bytes": progression::ARENA_BYTES, "audit_sample_bytes": summary.samples.bytes,
        "prefix_audit": report, "prefix_audit_seconds": audit_seconds,
        "startup_seconds": startup_seconds, "lookup_seconds": lookup_elapsed.as_secs_f64(),
        "queries_per_second": summary.total.attempts as f64 / lookup_elapsed.as_secs_f64(),
        "resumed_shards": resumed_shards, "resume_seconds": resume_elapsed.as_secs_f64(),
        "elapsed_seconds": start.elapsed().as_secs_f64(),
    });
    let summary_path = args.output.join("summary.json");
    if summary_path.exists() {
        let previous: serde_json::Value = read_json(&summary_path)?;
        for key in [
            "version",
            "batch",
            "protocol_sha256",
            "blueprint_digest",
            "corpus_blake3",
            "corpus_digest",
            "semantic_digest",
            "hands_by_stratum",
            "total",
            "by_street_seat",
            "by_stratum",
            "first_absent_by_query",
            "prefix_audit",
        ] {
            if previous[key] != result[key] {
                return Err("resumed occupancy summary mismatch".into());
            }
        }
    } else {
        publish(&summary_path, &result)?;
    }
    super::emit(&result)
}

pub(crate) fn audit(args: &AuditArgs) -> Result<(), Box<dyn Error>> {
    let blueprint = Blueprint::open(
        &args.blueprint,
        ReaderLimits {
            index_bytes: 256 * 1024 * 1024,
            ..ReaderLimits::default()
        },
    )?;
    let mut samples = Samples::new(read_branches(Some(&args.branches))?);
    let mut common: Option<ShardBinding> = None;
    for stratum in CorpusStratum::ALL {
        let name = stratum_name(stratum);
        let path = args.receipts.join(format!("{name}.jsonl"));
        let complete_path = args.receipts.join(format!("{name}.complete.json"));
        let mut reader = BufReader::new(File::open(&path)?);
        let mut buffer = String::new();
        let binding: ShardBinding = progression::read_line(&mut reader, &mut buffer)?
            .ok_or("missing occupancy shard binding")?;
        if binding.blueprint_digest != blueprint.digest()
            || binding.binding != Binding::new(&blueprint)
            || binding.stratum != stratum
            || binding.version != occupancy::VERSION
            || common.as_ref().is_some_and(|previous| {
                previous.batch != binding.batch
                    || previous.protocol_sha256 != binding.protocol_sha256
                    || previous.corpus_blake3 != binding.corpus_blake3
            })
        {
            return Err("occupancy audit binding mismatch".into());
        }
        validate_completion(&path, &complete_path, &binding)?;
        for hand in 0..binding.batch.configuration().2 {
            let receipt: HandReceipt =
                progression::read_line(&mut reader, &mut buffer)?.ok_or("missing audited hand")?;
            if receipt.hand != hand || receipt.stratum != stratum {
                return Err("audit hand ordering mismatch".into());
            }
            for query in &receipt.queries {
                samples.record(query)?;
            }
        }
        if progression::read_line::<HandReceipt>(&mut reader, &mut buffer)?.is_some() {
            return Err("unexpected audited hand".into());
        }
        common = Some(binding);
    }
    let result = serde_json::json!({
        "binding": common, "selected_branches": samples.seen_selected,
        "audit": samples.finish(&blueprint)?,
    });
    publish(&args.output, &result)?;
    super::emit(&result)
}

pub(crate) fn decision(args: &DecisionArgs) -> Result<(), Box<dyn Error>> {
    let evidence: DecisionEvidence = read_json(&args.evidence)?;
    super::emit(&occupancy::recommendation(&evidence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupancy_shard_resume_binding_and_integrity() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("limped.jsonl");
        let complete_path = directory.path().join("limped.complete.json");
        let binding = ShardBinding {
            version: occupancy::VERSION.into(),
            batch: Batch::Discovery,
            protocol_sha256: "a".repeat(64),
            corpus_blake3: "b".repeat(64),
            blueprint_digest: "c".repeat(64),
            binding: Binding {
                version: progression::VERSION.into(),
                artifact: [1; 32],
                rules: [2; 32],
                menu: [3; 32],
            },
            stratum: CorpusStratum::Limped,
        };
        // Isolated receipt with atomic publication, then a completed checksum binding.
        publish(&path, &binding).unwrap();
        let digest = file_digest(&path).unwrap();
        assert!(!complete_path.exists());
        publish(
            &complete_path,
            &Completion {
                binding: binding.clone(),
                digest: digest.clone(),
                bytes: fs::metadata(&path).unwrap().len(),
                hands: binding.batch.configuration().2,
                lookup_seconds: 1.0,
            },
        )
        .unwrap();
        let resumed = validate_completion(&path, &complete_path, &binding).unwrap();
        assert_eq!(resumed.digest, digest);
        let mut wrong = binding.clone();
        wrong.protocol_sha256 = "d".repeat(64);
        assert!(validate_completion(&path, &complete_path, &wrong).is_err());
        wrong = binding.clone();
        wrong.stratum = CorpusStratum::MultiRaised;
        assert!(validate_completion(&path, &complete_path, &wrong).is_err());
        wrong = binding.clone();
        wrong.batch = Batch::Holdout1;
        assert!(validate_completion(&path, &complete_path, &wrong).is_err());
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(validate_completion(&path, &complete_path, &binding).is_err());
    }
}
