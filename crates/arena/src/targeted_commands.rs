use std::{
    collections::BTreeSet,
    error::Error,
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use clap::Args;
use rinnegan_arena::{
    Encoding, IndexLayout,
    branch_occupancy::{self, QueryReceipt},
    coverage_progression::{self, Binding, CorpusStratum, PrefixAudit},
    probes::Category,
    targeted_evaluation::{self as m19, CorpusRecord, DecisionEvidence, HandCoverage},
};
use rinnegan_cards::deal;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::coverage_commands::DiagnosticEnvironment;

#[derive(Args)]
pub(crate) struct CorpusArgs {
    #[arg(long)]
    rules: PathBuf,
    #[arg(long)]
    batch: u8,
    #[arg(long)]
    output: PathBuf,
}

#[derive(Args)]
pub(crate) struct DiagnosticArgs {
    #[command(flatten)]
    environment: super::Environment,
    #[arg(long)]
    batch: u8,
    #[arg(long)]
    corpus: PathBuf,
    #[arg(long)]
    selection: PathBuf,
    #[arg(long)]
    protocol_sha256: String,
    #[arg(long)]
    output: PathBuf,
}

#[derive(Args)]
pub(crate) struct DealAuditArgs {
    #[arg(long)]
    corpus1: PathBuf,
    #[arg(long)]
    corpus2: PathBuf,
    /// Prior raw deal streams: seed:count (absolute pass IDs starting at zero).
    #[arg(long)]
    prior: Vec<String>,
    /// Audit the complete frozen discovery/training and earlier diagnostic streams.
    #[arg(long)]
    frozen_prior: bool,
}

#[derive(Args)]
pub(crate) struct StatisticsArgs {
    #[arg(long)]
    input: PathBuf,
}

fn stage(path: &Path) -> Result<tempfile::NamedTempFile, Box<dyn Error>> {
    Ok(tempfile::NamedTempFile::new_in(
        path.parent()
            .filter(|value| !value.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(".")),
    )?)
}

fn line(writer: &mut impl Write, value: &impl Serialize) -> Result<(), Box<dyn Error>> {
    serde_json::to_writer(&mut *writer, value)?;
    writeln!(writer)?;
    Ok(())
}

fn file_digest(path: &Path) -> Result<String, Box<dyn Error>> {
    let mut input = File::open(path)?;
    let mut hash = blake3::Hasher::new();
    let mut bytes = [0; 65536];
    loop {
        let n = input.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Ok(hash.finalize().to_hex().to_string())
}

pub(crate) fn corpus(args: &CorpusArgs) -> Result<(), Box<dyn Error>> {
    let rules = super::load_rules(&args.rules)?;
    let mut staged = stage(&args.output)?;
    let mut output = BufWriter::new(staged.as_file_mut());
    let mut deals = BTreeSet::new();
    let mut queries = 0;
    for stratum in CorpusStratum::ALL {
        for hand in 0..m19::HANDS_PER_STRATUM {
            let record = m19::corpus_record(&rules, args.batch, stratum, hand)?;
            if !deals.insert(record.deal_blake3.clone()) {
                return Err("duplicate M19 deal".into());
            }
            queries += record.hand.queries.len();
            line(&mut output, &record)?;
        }
    }
    output.flush()?;
    drop(output);
    staged.as_file().sync_all()?;
    staged.persist_noclobber(&args.output)?;
    super::emit(&json!({
        "version": m19::VERSION, "batch": args.batch, "hands": deals.len(),
        "queries": queries, "corpus_blake3": file_digest(&args.output)?
    }))
}

#[derive(Serialize)]
struct DiagnosticQuery {
    receipt: QueryReceipt,
    selected: bool,
    probabilities: Vec<f64>,
    uniform: bool,
}

#[derive(Serialize)]
struct DiagnosticHand {
    batch: u8,
    stratum: CorpusStratum,
    hand: u64,
    deal_blake3: String,
    all_in: bool,
    early_termination: bool,
    achieved: rinnegan_arena::probes::PotCategory,
    actual_raise: bool,
    queries: Vec<DiagnosticQuery>,
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn diagnostics(args: &DiagnosticArgs) -> Result<(), Box<dyn Error>> {
    if !is_digest(&args.protocol_sha256) {
        return Err("invalid protocol SHA-256".into());
    }
    let environment = DiagnosticEnvironment::load(&args.environment)?;
    if environment.blueprint.metadata().encoding != Encoding::F32
        || !matches!(
            args.environment.open.index_layout.into(),
            IndexLayout::Legacy
        )
        || args.environment.open.runtime_backend.is_some()
        || args.environment.open.cache_strategy.is_some()
        || args.environment.open.runtime_memory_bytes.is_some()
    {
        return Err("M19 requires qualified legacy f32 reader".into());
    }
    let selected: Vec<String> =
        serde_json::from_slice(&super::read_bounded(&args.selection, 64 * 1024)?)?;
    let paths = selected
        .iter()
        .map(|path| branch_occupancy::decode_path(path))
        .collect::<Result<Vec<_>, _>>()?;
    if paths.is_empty()
        || paths.len() > 32
        || paths.iter().any(Vec::is_empty)
        || selected.iter().collect::<BTreeSet<_>>().len() != selected.len()
    {
        return Err("invalid selected branch set".into());
    }

    let mut staged = stage(&args.output)?;
    let mut output = BufWriter::new(staged.as_file_mut());
    let mut input = BufReader::new(File::open(&args.corpus)?);
    let mut buffer = String::new();
    let mut audit = PrefixAudit::default();
    let mut index = 0;
    let corpus_digest = file_digest(&args.corpus)?;
    line(
        &mut output,
        &json!({
            "version": m19::VERSION, "batch": args.batch, "protocol_sha256": args.protocol_sha256,
            "corpus_blake3": corpus_digest, "selection_blake3": file_digest(&args.selection)?,
            "blueprint_digest": environment.blueprint.digest(), "binding": Binding::new(&environment.blueprint)
        }),
    )?;
    let mut seen = BTreeSet::new();
    for stratum in CorpusStratum::ALL {
        for hand in 0..m19::HANDS_PER_STRATUM {
            let record: CorpusRecord = coverage_progression::read_line(&mut input, &mut buffer)?
                .ok_or("short M19 corpus")?;
            if record != m19::corpus_record(&environment.rules, args.batch, stratum, hand)?
                || !seen.insert(record.deal_blake3.clone())
            {
                return Err("M19 corpus replay mismatch".into());
            }
            let mut queries = Vec::new();
            for query in &record.hand.queries {
                let receipt = branch_occupancy::diagnose(
                    &environment.blueprint,
                    &environment.rules,
                    &environment.model,
                    query,
                    index,
                    stratum,
                    record.hand.achieved,
                )?;
                if matches!(
                    receipt.classification.category,
                    Category::Invalid
                        | Category::Incompatible
                        | Category::OffTree
                        | Category::UndefinedAverage
                ) {
                    return Err("invalid M19 coverage classification".into());
                }
                let selected = receipt
                    .path_hex
                    .as_ref()
                    .is_some_and(|path| selected.iter().any(|prefix| path.starts_with(prefix)));
                let lookup =
                    environment
                        .blueprint
                        .lookup(query, &environment.rules, &environment.model)?;
                let uniform = lookup
                    .probabilities
                    .iter()
                    .all(|value| (*value - 1.0 / lookup.probabilities.len() as f64).abs() <= 1e-12);
                audit.record(receipt.key.clone(), &receipt.classification);
                queries.push(DiagnosticQuery {
                    receipt,
                    selected,
                    probabilities: lookup.probabilities,
                    uniform,
                });
                index += 1;
            }
            line(
                &mut output,
                &DiagnosticHand {
                    batch: args.batch,
                    stratum,
                    hand,
                    deal_blake3: record.deal_blake3,
                    all_in: record.hand.all_in,
                    early_termination: record.hand.early_termination,
                    achieved: record.hand.achieved,
                    actual_raise: record.hand.terminal_history.iter().any(|event| matches!(event,
                        rinnegan_game::PublicEvent::Action(action) if matches!(action.action, rinnegan_game::Action::RaiseTo(_)))),
                    queries,
                },
            )?;
        }
    }
    if coverage_progression::read_line::<CorpusRecord>(&mut input, &mut buffer)?.is_some() {
        return Err("trailing M19 corpus hand".into());
    }
    let samples = audit.validate(&environment.blueprint)?;
    output.flush()?;
    drop(output);
    staged.as_file().sync_all()?;
    staged.persist_noclobber(&args.output)?;
    super::emit(&json!({
        "version": m19::VERSION, "hands": seen.len(), "queries": index, "prefix_audit_samples": samples,
        "corpus_blake3": corpus_digest, "receipts_blake3": file_digest(&args.output)?,
        "blueprint_digest": environment.blueprint.digest()
    }))
}

pub(crate) fn deal_audit(args: &DealAuditArgs) -> Result<(), Box<dyn Error>> {
    let mut seen = BTreeSet::new();
    for (batch, path) in [(1, &args.corpus1), (2, &args.corpus2)] {
        let mut input = BufReader::new(File::open(path)?);
        let mut buffer = String::new();
        for stratum in CorpusStratum::ALL {
            for hand in 0..m19::HANDS_PER_STRATUM {
                let record: CorpusRecord =
                    coverage_progression::read_line(&mut input, &mut buffer)?
                        .ok_or("short M19 deal audit corpus")?;
                let expected =
                    deal(m19::seed(batch, stratum, m19::DECK_SEED)?, hand).canonical_bytes();
                if record.batch != batch
                    || record.hand.stratum != stratum
                    || record.hand.hand != hand
                    || record.deal_blake3 != blake3::hash(&expected).to_hex().as_str()
                    || !seen.insert(expected)
                {
                    return Err("M19 deal audit failed".into());
                }
            }
        }
        if coverage_progression::read_line::<CorpusRecord>(&mut input, &mut buffer)?.is_some() {
            return Err("trailing deal audit hand".into());
        }
    }
    let mut prior_deals = 0_u64;
    let mut prior = args.prior.clone();
    if args.frozen_prior {
        prior.extend(
            [
                "17:10042368",
                "29:1000032",
                "43:1000032",
                "23005:1024",
                "23006:2048",
                "23001:256",
                "23002:8192",
                "23007:512",
            ]
            .map(str::to_owned),
        );
        for batch in [
            branch_occupancy::Batch::Discovery,
            branch_occupancy::Batch::Holdout1,
            branch_occupancy::Batch::Holdout2,
        ] {
            let (domain, seed, hands) = batch.configuration();
            for stratum in CorpusStratum::ALL {
                prior.push(format!("{}:{hands}", stratum.seed_for(domain, seed)));
            }
        }
    }
    for spec in &prior {
        let (seed, count) = spec.split_once(':').ok_or("expected prior seed:count")?;
        let seed: u64 = seed.parse()?;
        let count: u64 = count.parse()?;
        for pass in 0..count {
            if seen.contains(&deal(seed, pass).canonical_bytes()) {
                return Err("M19 deal collides with prior stream".into());
            }
        }
        prior_deals = prior_deals
            .checked_add(count)
            .ok_or("deal count overflow")?;
    }
    let mut group_deals = 0_u64;
    if args.frozen_prior {
        let phase23: serde_json::Value =
            serde_json::from_str(include_str!("../../../docs/decisions/paired-arena-v1.json"))?;
        for study in phase23["studies"]
            .as_array()
            .ok_or("missing Phase23 studies")?
        {
            let id = study["id"].as_str().ok_or("missing study ID")?;
            let seed = study["deck_seed"].as_u64().ok_or("missing study seed")?;
            let groups = study["groups"].as_u64().unwrap_or(8192);
            for group in 0..groups {
                if seen.contains(
                    &rinnegan_arena::lineup::deck_for_group(id, seed, group)
                        .deal()
                        .canonical_bytes(),
                ) {
                    return Err("M19 deal collides with paired study".into());
                }
            }
            group_deals = group_deals
                .checked_add(groups)
                .ok_or("group count overflow")?;
        }
    }
    for group in 0..256 {
        if seen.contains(
            &rinnegan_arena::lineup::deck_for_group(
                "m19-targeted-v1-safety",
                m19::DECK_SEED,
                group,
            )
            .deal()
            .canonical_bytes(),
        ) {
            return Err("M19 diagnostic and safety deals collide".into());
        }
    }
    super::emit(
        &json!({"version": m19::VERSION, "distinct_m19_deals": seen.len(), "phase23_group_deals_scanned": group_deals,
        "m19_safety_group_deals_scanned": 256,
        "prior_deals_scanned": prior_deals, "prior_streams": prior, "collisions": 0}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatisticsInput {
    strata: Vec<Vec<HandCoverage>>,
    evidence: DecisionEvidence,
}
pub(crate) fn statistics(args: &StatisticsArgs) -> Result<(), Box<dyn Error>> {
    let mut input: StatisticsInput =
        serde_json::from_slice(&super::read_bounded(&args.input, 1024 * 1024)?)?;
    input.evidence.interval = m19::paired_coverage_interval(&input.strata);
    super::emit(
        &json!({"interval": input.evidence.interval, "verdict": m19::verdict(&input.evidence)}),
    )
}
