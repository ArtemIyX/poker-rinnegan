use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Instant,
};

use clap::Args;
use rinnegan_abstraction::artifact::{ArtifactSpec, VerifiedArtifact};
use rinnegan_arena::{
    bootstrap::{GroupUtility, analyze as analyze_groups, analyze_team, pilot_admission},
    codec::{Blueprint, BlueprintMetadata, ReaderLimits},
    lineup::{Agent, Arena, GroupRecord},
    probes::{AttackerFit, CoverageAccumulator, DiagnosticRule, run_probes},
};
use rinnegan_game::ValidatedRules;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const ARENA_BYTES: usize = 512 * 1024 * 1024;
const SCRATCH_BYTES: usize = 32 * 1024 * 1024;
const INPUT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Args, Clone)]
pub(crate) struct StudyArgs {
    #[arg(long)]
    protocol: PathBuf,
    #[arg(long)]
    inputs: PathBuf,
    #[arg(long)]
    study: String,
    #[arg(long)]
    out: PathBuf,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long)]
    admission: Option<PathBuf>,
    #[arg(long)]
    attacker: Option<PathBuf>,
    #[arg(long)]
    progression_inputs: Option<PathBuf>,
    /// Stop at this many complete groups, retaining a resumable comparison.
    #[arg(long)]
    stop_after: Option<u64>,
}

#[derive(Args)]
pub(crate) struct ReplayArgs {
    #[command(flatten)]
    study: StudyArgs,
    #[arg(long)]
    group: u64,
}

#[derive(Deserialize, Serialize)]
struct Study {
    id: String,
    candidate: String,
    incumbent: String,
    opponents: Vec<String>,
    groups: Option<u64>,
    deck_seed: u64,
    strategy_seed: u64,
    bootstrap_seed: u64,
    profile: String,
    layout: String,
}

#[derive(Deserialize)]
struct Protocol {
    version: String,
    studies: Vec<Study>,
}

#[derive(Deserialize)]
struct PolicyInput {
    path: PathBuf,
    digest: String,
    model: PathBuf,
    metadata: BlueprintMetadata,
}

#[derive(Deserialize)]
struct Inputs {
    version: String,
    policies: BTreeMap<String, PolicyInput>,
    rules: PathBuf,
    corpus: PathBuf,
}

struct Binding {
    study: Study,
    protocol_hash: String,
    study_hash: String,
    groups: Option<u64>,
    readers: BTreeMap<String, Blueprint>,
    rules: ValidatedRules,
    model: VerifiedArtifact,
    index_bytes: usize,
    coverage_key_budget_bytes: usize,
    corpus: PathBuf,
    attacker: Option<AttackerFit>,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, Box<dyn Error>> {
    Ok(serde_json::from_slice(&super::read_bounded(
        path,
        INPUT_BYTES,
    )?)?)
}

fn rule(name: &str) -> Option<DiagnosticRule> {
    match name {
        "uniform" => Some(DiagnosticRule::Uniform),
        "passive" => Some(DiagnosticRule::Passive),
        "aggressive" => Some(DiagnosticRule::Aggressive),
        "heuristic" => Some(DiagnosticRule::PositionAware),
        _ => None,
    }
}

impl Binding {
    fn load(args: &StudyArgs, fitting: bool) -> Result<Self, Box<dyn Error>> {
        let protocol_bytes = super::read_bounded(&args.protocol, INPUT_BYTES)?;
        let protocol: Protocol = serde_json::from_slice(&protocol_bytes)?;
        let protocol_hash = blake3::hash(&protocol_bytes).to_hex().to_string();
        let mut inputs: Inputs = read_json(&args.inputs)?;
        if let Some(path) = &args.progression_inputs {
            #[derive(Deserialize)]
            struct Progression {
                policies: BTreeMap<String, PolicyInput>,
            }
            let progression: Progression = read_json(path)?;
            if !args.study.starts_with("progression-") && !args.study.starts_with("calibration-") {
                return Err("progression receipt supplied for an unrelated study".into());
            }
            for (name, policy) in progression.policies {
                if inputs.policies.insert(name, policy).is_some() {
                    return Err("progression receipt duplicates frozen archive input".into());
                }
            }
        }
        if protocol.version != "paired-arena-v1" || inputs.version != "paired-arena-inputs-v1" {
            return Err("unsupported protocol or archive input version".into());
        }
        let mut ids = BTreeSet::new();
        if protocol.studies.iter().any(|study| !ids.insert(&study.id)) {
            return Err("duplicate study identifier in protocol".into());
        }
        let study = protocol
            .studies
            .into_iter()
            .find(|study| study.id == args.study)
            .ok_or("study is absent from protocol")?;
        let groups = match (study.groups, args.admission.as_ref()) {
            (Some(groups), None) => Some(groups),
            (None, Some(path)) if study.id == "primary" => {
                let receipt: Value = read_json(path)?;
                if receipt["protocol_hash"] != protocol_hash
                    || receipt["pilot_study"] != "primary-pilot"
                    || receipt["admitted"] != true
                {
                    return Err("incompatible resource-admission receipt".into());
                }
                let count = receipt["admitted_groups"]
                    .as_u64()
                    .ok_or("admitted group count absent")?;
                let pilot = &receipt["pilot"];
                let requested = pilot["required_groups"]
                    .as_u64()
                    .ok_or("pilot requested groups absent")?;
                if count != requested.clamp(1024, 8192)
                    || pilot["pilot_groups"] != 256
                    || pilot["admitted_groups"] != count
                    || receipt["projected_peak_working_set_bytes"]
                        .as_u64()
                        .is_none_or(|peak| peak == 0 || peak > ARENA_BYTES as u64)
                {
                    return Err("invalid admitted group count or resource receipt".into());
                }
                Some(count)
            }
            (None, None) => None,
            _ => return Err("unexpected admission on fixed-size study".into()),
        };
        let mut labels: BTreeSet<_> = study.opponents.iter().map(String::as_str).collect();
        labels.insert(&study.candidate);
        labels.insert(&study.incumbent);
        let mut readers = BTreeMap::new();
        let mut index_bytes = 0usize;
        let mut digests = BTreeMap::new();
        for label in labels {
            if rule(label).is_some() || label == "attacker-frozen" {
                continue;
            }
            let input = inputs
                .policies
                .get(label)
                .ok_or_else(|| format!("missing archived blueprint input: {label}"))?;
            let limits = ReaderLimits {
                index_bytes: (ARENA_BYTES - SCRATCH_BYTES - index_bytes).min(256 * 1024 * 1024),
                card_model_bytes: ARENA_BYTES - SCRATCH_BYTES - index_bytes,
                ..ReaderLimits::default()
            };
            let reader = Blueprint::open(&args.root.join(&input.path), limits)?;
            if reader.digest() != input.digest || reader.metadata() != &input.metadata {
                return Err(format!("archive receipt mismatch: {label}").into());
            }
            index_bytes = index_bytes
                .checked_add(reader.index_bytes())
                .ok_or("index overflow")?;
            digests.insert(label, reader.digest().to_owned());
            readers.insert(label.to_owned(), reader);
        }
        let reference = inputs
            .policies
            .get(&study.incumbent)
            .ok_or("incumbent absent")?;
        let (buckets, training_count, held_out_count) = match study.profile.as_str() {
            "local12" => ([12; 3], 10_000, 2_000),
            "micro" => ([4; 3], 128, 32),
            _ => return Err("unsupported study profile".into()),
        };
        let model = VerifiedArtifact::load(
            &args.root.join(&reference.model),
            ArtifactSpec {
                seed: 17,
                buckets,
                training_count,
                held_out_count,
                card_budget_bytes: ARENA_BYTES - SCRATCH_BYTES - index_bytes,
            },
        )?;
        // A matched exact key must exist in both archived readers. Charge the
        // smaller row count at a conservative 128 bytes per stored 64-byte digest.
        let candidate_rows = readers
            .get(&study.candidate)
            .ok_or("candidate must be archived")?
            .row_count();
        let incumbent_rows = readers
            .get(&study.incumbent)
            .ok_or("incumbent must be archived")?
            .row_count();
        let coverage_key_budget_bytes = candidate_rows.min(incumbent_rows).saturating_mul(128);
        let model_bytes = model.model_bytes();
        let model_scratch = model.scratch_bytes();
        if index_bytes
            .saturating_add(model_bytes)
            .saturating_add(model_scratch)
            .saturating_add(SCRATCH_BYTES)
            .saturating_add(coverage_key_budget_bytes)
            > ARENA_BYTES
        {
            return Err("aggregate arena memory exceeds 512 MiB".into());
        }
        let rules_path = args.root.join(&inputs.rules);
        let rules_bytes = super::read_bounded(&rules_path, 64 * 1024)?;
        let rules = super::load_rules(&rules_path)?;
        for reader in readers.values() {
            reader.check_environment(&rules, &model)?;
        }
        let model_identity = blake3::Hash::from(model.identity()).to_hex().to_string();
        let attacker: Option<AttackerFit> = args
            .attacker
            .as_ref()
            .map(|path| read_json(path))
            .transpose()?;
        if study.opponents.iter().any(|name| name == "attacker-frozen")
            && !fitting
            && attacker.is_none()
        {
            return Err("frozen attacker receipt required".into());
        }
        if let Some(fit) = &attacker
            && (study.id != "attacker-challenge"
                || fit.hands != 2048
                || fit.deck_seed != 23006
                || fit.strategy_seed != 23006
                || digests.get(study.incumbent.as_str()) != Some(&fit.target_digest)
                || study.opponents.len() != 5
                || study.opponents[1..]
                    .iter()
                    .zip(&fit.background_digests)
                    .any(|(label, digest)| digests.get(label.as_str()) != Some(digest)))
        {
            return Err("incompatible frozen attacker receipt".into());
        }
        let study_hash = blake3::hash(&serde_json::to_vec(&json!({
            "protocol_hash": protocol_hash,
            "study": study,
            "groups": groups,
            "policy_digests": digests,
            "rules_hash": blake3::hash(&rules_bytes).to_hex().to_string(),
            "model_identity": model_identity,
            "attacker": attacker,
        }))?)
        .to_hex()
        .to_string();
        Ok(Self {
            study,
            protocol_hash,
            study_hash,
            groups,
            readers,
            rules,
            model,
            index_bytes,
            coverage_key_budget_bytes,
            corpus: args.root.join(inputs.corpus),
            attacker,
        })
    }

    fn agent(&self, label: &str) -> Result<Agent<'_>, Box<dyn Error>> {
        if let Some(reader) = self.readers.get(label) {
            return Ok(Agent::Blueprint(reader));
        }
        if let Some(rule) = rule(label) {
            return Ok(Agent::Rule(rule));
        }
        if label == "attacker-frozen" {
            return Ok(Agent::Restricted(
                self.attacker
                    .as_ref()
                    .ok_or("missing attacker fit")?
                    .selected,
            ));
        }
        Err(format!("unknown arena agent: {label}").into())
    }

    fn arena(&self) -> Result<Arena<'_>, Box<dyn Error>> {
        let candidate = self.agent(&self.study.candidate)?;
        let incumbent = self.agent(&self.study.incumbent)?;
        let opponents = self
            .study
            .opponents
            .iter()
            .map(|label| self.agent(label))
            .collect::<Result<Vec<_>, _>>()?;
        let (candidate_opponents, incumbent_opponents): ([Agent<'_>; 5], [Agent<'_>; 5]) =
            match self.study.layout.as_str() {
                "single" => {
                    let ordered = opponents
                        .try_into()
                        .map_err(|_| "study needs five ordered opponents")?;
                    (ordered, ordered)
                }
                "direct" => {
                    let [_, a, b, c, d] = opponents
                        .try_into()
                        .map_err(|_| "direct study needs four common opponents")?;
                    ([incumbent, a, b, c, d], [candidate, a, b, c, d])
                }
                "team" if opponents.is_empty() => (
                    [incumbent, candidate, incumbent, candidate, incumbent],
                    [candidate, incumbent, candidate, incumbent, candidate],
                ),
                _ => return Err("invalid study layout".into()),
            };
        let arena = Arena::new(
            &self.rules,
            &self.model,
            &self.study.id,
            &self.study_hash,
            self.study.deck_seed,
            self.study.strategy_seed,
            candidate,
            incumbent,
            candidate_opponents,
        )?;
        if self.study.layout == "team" {
            Ok(arena.with_team()?)
        } else {
            Ok(arena.with_opponents_by_arm(candidate_opponents, incumbent_opponents)?)
        }
    }

    fn receipt(&self) -> Value {
        json!({
            "study": self.study.id,
            "protocol_hash": self.protocol_hash,
            "study_hash": self.study_hash,
            "groups": self.groups,
            "index_bytes": self.index_bytes,
            "model_bytes": self.model.model_bytes(),
            "model_identity": blake3::Hash::from(self.model.identity()).to_hex().to_string(),
            "model_scratch_bytes": self.model.scratch_bytes(),
            "group_and_analysis_budget_bytes": SCRATCH_BYTES,
            "coverage_key_budget_bytes": self.coverage_key_budget_bytes,
            "arena_budget_bytes": ARENA_BYTES,
        })
    }
}

fn atomic_json(path: &Path, value: &impl Serialize) -> Result<(), Box<dyn Error>> {
    let dir = path.parent().ok_or("output parent absent")?;
    fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec(value)?;
    if path.exists() {
        if fs::read(path)? != bytes {
            return Err(format!("immutable receipt differs: {}", path.display()).into());
        }
        return Ok(());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist_noclobber(path)?;
    Ok(())
}

pub(crate) fn validate(args: &StudyArgs) -> Result<(), Box<dyn Error>> {
    let binding = Binding::load(args, false)?;
    binding.arena()?;
    super::emit(&binding.receipt())
}

fn traced(group: u64) -> bool {
    group.is_multiple_of(256)
}

pub(crate) fn execute(args: &StudyArgs) -> Result<(), Box<dyn Error>> {
    let binding = Binding::load(args, false)?;
    let groups = binding
        .groups
        .ok_or("held-out evaluation requires sample admission")?;
    let arena = binding.arena()?;
    let dir = args.out.join("groups");
    fs::create_dir_all(&dir)?;
    atomic_json(&args.out.join("study.json"), &binding.receipt())?;
    let existing: BTreeSet<u64> = GroupRecord::committed_ids(&dir)?.into_iter().collect();
    for &group in &existing {
        GroupRecord::load(&dir, &binding.study_hash, group)?;
    }
    if existing.iter().any(|group| *group >= groups) {
        return Err("group outside admitted sample".into());
    }
    let start = Instant::now();
    let mut completed = existing.len() as u64;
    let limit = args.stop_after.unwrap_or(groups).min(groups);
    let initial = completed;
    for group in 0..groups {
        if completed >= limit {
            break;
        }
        if !existing.contains(&group) {
            arena.play_group(group, traced(group))?.publish(&dir)?;
            completed += 1;
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let added = completed - initial;
    super::emit(&json!({
        "study": binding.study.id, "study_hash": binding.study_hash,
        "committed_groups": completed, "admitted_groups": groups,
        "new_groups": added, "new_hands": 12 * added,
        "elapsed_seconds": elapsed, "groups_per_second": added as f64 / elapsed,
        "hands_per_second": 12.0 * added as f64 / elapsed,
        "complete": completed == groups, "resources": binding.receipt(),
    }))
}

pub(crate) fn replay(args: &ReplayArgs) -> Result<(), Box<dyn Error>> {
    let binding = Binding::load(&args.study, false)?;
    let record = binding
        .arena()?
        .play_group(args.group, traced(args.group))?;
    let dir = args.study.out.join("groups");
    if dir.exists() {
        let original = GroupRecord::load(&dir, &binding.study_hash, args.group)?;
        if serde_json::to_vec(&record)? != serde_json::to_vec(&original)? {
            return Err("replayed group differs from committed record".into());
        }
    }
    super::emit(&record)
}

pub(crate) fn analyze(args: &StudyArgs, publish_utilities: bool) -> Result<(), Box<dyn Error>> {
    let binding = Binding::load(args, false)?;
    let dir = args.out.join("groups");
    let ids = GroupRecord::committed_ids(&dir)?;
    let expected = binding.groups.ok_or("sample size absent")?;
    if ids.len() as u64 != expected || ids.iter().enumerate().any(|(i, group)| *group != i as u64) {
        return Err("incomplete study: analysis requires every admitted group".into());
    }
    let mut utilities = Vec::with_capacity(ids.len());
    let mut coverage = CoverageAccumulator::default();
    for id in ids {
        let record = GroupRecord::load(&dir, &binding.study_hash, id)?;
        utilities.push(if binding.study.layout == "team" {
            GroupUtility::from_team_record(&record)?
        } else {
            GroupUtility::from_record(&record)?
        });
        for pair in &record.pairs {
            for entry in pair
                .candidate
                .coverage
                .iter()
                .chain(&pair.incumbent.coverage)
            {
                coverage.record(entry)?;
            }
        }
    }
    if binding.study.id == "primary-pilot" {
        return super::emit(&json!({
            "study": binding.study.id,
            "protocol_hash": binding.protocol_hash,
            "study_hash": binding.study_hash,
            "pilot_admission": pilot_admission(&utilities)?,
        }));
    }
    let report = if binding.study.layout == "team" {
        analyze_team(
            &binding.study.id,
            &utilities,
            binding.study.bootstrap_seed,
            None,
        )?
    } else {
        analyze_groups(
            &binding.study.id,
            &utilities,
            binding.study.bootstrap_seed,
            None,
        )?
    };
    if publish_utilities {
        atomic_json(&args.out.join("group-utilities.json"), &utilities)?;
    }
    super::emit(
        &json!({"study_hash": binding.study_hash, "statistics": report, "coverage": coverage.finish()}),
    )
}

pub(crate) fn probes(args: &StudyArgs) -> Result<(), Box<dyn Error>> {
    let binding = Binding::load(args, false)?;
    let candidate = binding
        .readers
        .get(&binding.study.candidate)
        .ok_or("candidate input absent")?;
    let incumbent = binding
        .readers
        .get(&binding.study.incumbent)
        .ok_or("incumbent input absent")?;
    let corpus = super::read_corpus(&binding.corpus)?;
    let diagnostic = rinnegan_arena::probes::diagnostic_corpus(&binding.rules)?;
    atomic_json(&args.out.join("diagnostic-corpus.json"), &diagnostic)?;
    if corpus.len() != 1303 {
        return Err("Phase 22 corpus count mismatch".into());
    }
    super::emit(&run_probes(
        candidate,
        incumbent,
        &binding.rules,
        &binding.model,
        &corpus,
    )?)
}

pub(crate) fn fit_attacker(args: &StudyArgs) -> Result<(), Box<dyn Error>> {
    let binding = Binding::load(args, true)?;
    if binding.study.id != "attacker-challenge" {
        return Err("attacker fitting requires frozen challenge study".into());
    }
    let target = binding.agent(&binding.study.incumbent)?;
    let backgrounds: [Agent<'_>; 4] = binding.study.opponents[1..]
        .iter()
        .map(|label| binding.agent(label))
        .collect::<Result<Vec<_>, _>>()?
        .try_into()
        .map_err(|_| "attacker fitting requires four background policies")?;
    let fit_hash = blake3::hash(format!("{}:attacker-fit-v1", binding.protocol_hash).as_bytes())
        .to_hex()
        .to_string();
    let arena = Arena::new(
        &binding.rules,
        &binding.model,
        "attacker-fitting",
        &fit_hash,
        23006,
        23006,
        target,
        target,
        [target; 5],
    )?;
    let fitted = rinnegan_arena::probes::fit_attacker(&arena, target, backgrounds)?;
    atomic_json(&args.out.join("attacker-fit.json"), &fitted)?;
    super::emit(&fitted)
}
