//! Paired arena execution. Decks and settlement stay inside the harness.
use std::{
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};

use rinnegan_abstraction::{MenuId, artifact::VerifiedArtifact};
use rinnegan_cards::{Deal, Deck};
use rinnegan_game::{
    Action, ActionError, HandContext, Phase, PublicEvent, PublicState, SEAT_COUNT, Seat,
    ValidatedRules, apply, legal_actions, reveal_next, settle,
};
use rinnegan_store::policy::street_index;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use crate::probes::DiagnosticRule as Rule;
use crate::{
    Blueprint, LookupError, VisibleQuery,
    probes::{Category, CoverageObservation},
};

/// Versioned master seed domains are supplied by the frozen study.
pub const STRATEGY_GENERATOR: &str = "blake3-paired-strategy-v1-high53";
pub const DECK_GENERATOR: &str = "blake3-paired-deck-v1-chacha12";
const TRACE_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ArenaError {
    #[error("arena invariant: {0}")]
    Invalid(&'static str),
    #[error("arena I/O: {0}")]
    Io(#[from] io::Error),
    #[error("arena record JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Lookup(#[from] LookupError),
    #[error(transparent)]
    Game(#[from] ActionError),
}

#[derive(Clone, Copy)]
pub enum Agent<'a> {
    Blueprint(&'a Blueprint),
    Rule(Rule),
    Restricted([Rule; SEAT_COUNT]),
}

impl<'a> Agent<'a> {
    fn identity(self) -> String {
        match self {
            Self::Blueprint(blueprint) => blueprint.digest().to_owned(),
            Self::Rule(rule) => format!("diagnostic-v1:{rule:?}"),
            Self::Restricted(rules) => format!("restricted-v1:{rules:?}"),
        }
    }

    fn blueprint(self) -> Option<&'a Blueprint> {
        match self {
            Self::Blueprint(blueprint) => Some(blueprint),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandRecord {
    pub utilities: [i64; SEAT_COUNT],
    pub seats: [String; SEAT_COUNT],
    pub transcript_digest: String,
    pub coverage: Vec<CoverageObservation>,
    pub trace: Option<Vec<PublicEvent>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotationPair {
    pub rotation: u8,
    pub candidate: HandRecord,
    pub incumbent: HandRecord,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupRecord {
    pub study_hash: String,
    pub group_id: u64,
    pub deck_digest: String,
    pub focal_count: u8,
    pub pairs: [RotationPair; SEAT_COUNT],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    schema: u32,
    checksum: String,
    complete: bool,
    record: GroupRecord,
}

fn digest(value: &impl Serialize) -> Result<String, ArenaError> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl HandRecord {
    fn validate(&self) -> Result<(), ArenaError> {
        if self
            .utilities
            .iter()
            .any(|&value| !(-10_000..=50_000).contains(&value))
            || self.utilities.iter().sum::<i64>() != 0
            || self.seats.iter().any(String::is_empty)
            || !is_digest(&self.transcript_digest)
        {
            return Err(ArenaError::Invalid("hand accounting or identity"));
        }
        if let Some(trace) = &self.trace {
            if digest(trace)? != self.transcript_digest {
                return Err(ArenaError::Invalid("transcript checksum"));
            }
            match trace.last() {
                Some(PublicEvent::Settlement { settlement, .. })
                    if settlement.utilities == self.utilities
                        && settlement
                            .final_stacks
                            .iter()
                            .map(|chips| chips.get())
                            .sum::<u64>()
                            == 60_000 => {}
                _ => return Err(ArenaError::Invalid("terminal settlement")),
            }
        }
        Ok(())
    }
}

/// Focal positions are an explicit layout property, independent of policy equality.
fn is_focal(rotation: usize, seat: usize, focal_count: u8) -> bool {
    if focal_count == 3 {
        seat % 2 == rotation % 2
    } else {
        seat == rotation
    }
}

impl GroupRecord {
    /// Integer paired net chip differences summed over each physical seat's focal appearances.
    pub fn differences(&self) -> [i64; SEAT_COUNT] {
        std::array::from_fn(|seat| {
            self.pairs
                .iter()
                .filter(|pair| is_focal(usize::from(pair.rotation), seat, self.focal_count))
                .map(|pair| pair.candidate.utilities[seat] - pair.incumbent.utilities[seat])
                .sum()
        })
    }

    pub fn validate(&self) -> Result<(), ArenaError> {
        if !is_digest(&self.study_hash) || !is_digest(&self.deck_digest) {
            return Err(ArenaError::Invalid("study or deck identity"));
        }
        if !matches!(self.focal_count, 1 | 3) {
            return Err(ArenaError::Invalid("invalid number of focal seats"));
        }
        for (rotation, pair) in self.pairs.iter().enumerate() {
            if usize::from(pair.rotation) != rotation {
                return Err(ArenaError::Invalid(
                    "missing, duplicate or reordered rotation",
                ));
            }
            pair.candidate.validate()?;
            pair.incumbent.validate()?;
            let paired_blueprints = is_digest(&pair.candidate.seats[rotation])
                && is_digest(&pair.incumbent.seats[rotation]);
            for (arm, hand) in [&pair.candidate, &pair.incumbent].into_iter().enumerate() {
                for observation in &hand.coverage {
                    let matched = observation.categories == [Category::Exact; 2];
                    if !paired_blueprints
                        || observation.arm != arm
                        || observation.seat >= SEAT_COUNT
                        || !is_focal(rotation, observation.seat, self.focal_count)
                        || observation.street >= 4
                        || observation.categories.iter().any(|category| {
                            matches!(
                                category,
                                Category::OffTree | Category::Incompatible | Category::Invalid
                            )
                        })
                        || observation
                            .matched_exact_key
                            .as_deref()
                            .is_some_and(is_digest)
                            != matched
                        || observation.matched_exact_key.is_some() != matched
                    {
                        return Err(ArenaError::Invalid("focal coverage reconciliation"));
                    }
                }
                if paired_blueprints && let Some(trace) = &hand.trace {
                    let decisions = trace.iter().filter_map(|event| match event {
                        PublicEvent::Action(action)
                            if is_focal(rotation, action.actor.index(), self.focal_count) =>
                        {
                            Some((action.actor.index(), street_index(action.street)))
                        }
                        _ => None,
                    });
                    if hand
                        .coverage
                        .iter()
                        .map(|observation| (observation.seat, observation.street))
                        .ne(decisions)
                    {
                        return Err(ArenaError::Invalid(
                            "focal coverage count does not match trace",
                        ));
                    }
                }
            }
            for seat in 0..SEAT_COUNT {
                if self.focal_count == 3 {
                    let is_focal = is_focal(rotation, seat, self.focal_count);
                    let (candidate, incumbent) = if is_focal {
                        (
                            &pair.candidate.seats[rotation],
                            &pair.incumbent.seats[rotation],
                        )
                    } else {
                        (
                            &pair.incumbent.seats[rotation],
                            &pair.candidate.seats[rotation],
                        )
                    };
                    if &pair.candidate.seats[seat] != candidate
                        || &pair.incumbent.seats[seat] != incumbent
                    {
                        return Err(ArenaError::Invalid("noncomplementary team seat maps"));
                    }
                }
                let index = (seat + SEAT_COUNT - rotation) % SEAT_COUNT;
                if pair.candidate.seats[seat] != self.pairs[0].candidate.seats[index]
                    || pair.incumbent.seats[seat] != self.pairs[0].incumbent.seats[index]
                {
                    return Err(ArenaError::Invalid("inconsistent seat maps"));
                }
            }
        }
        Ok(())
    }

    pub fn checksum(&self) -> Result<String, ArenaError> {
        digest(self)
    }

    pub fn path(directory: &Path, group_id: u64) -> PathBuf {
        directory.join(format!("group-{group_id:020}.json"))
    }

    /// The only committed representation is a complete, validated envelope.
    /// No-clobber publication prevents accidentally replacing another worker's group.
    pub fn publish(&self, directory: &Path) -> Result<(), ArenaError> {
        self.validate()?;
        fs::create_dir_all(directory)?;
        let envelope = Envelope {
            schema: 2,
            checksum: self.checksum()?,
            complete: true,
            record: self.clone(),
        };
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(temporary.as_file_mut(), &envelope)?;
        temporary.write_all(b"\n")?;
        temporary.as_file().sync_all()?;
        temporary
            .persist_noclobber(Self::path(directory, self.group_id))
            .map_err(|error| error.error)?;
        #[cfg(unix)]
        File::open(directory)?.sync_all()?;
        Ok(())
    }

    pub fn load(directory: &Path, study_hash: &str, group_id: u64) -> Result<Self, ArenaError> {
        let file = File::open(Self::path(directory, group_id))?;
        if file.metadata()?.len() > TRACE_LIMIT {
            return Err(ArenaError::Invalid("oversized group envelope"));
        }
        let envelope: Envelope = serde_json::from_reader(BufReader::new(file))?;
        let record = envelope.record;
        if envelope.schema != 2
            || !envelope.complete
            || envelope.checksum != record.checksum()?
            || record.study_hash != study_hash
            || record.group_id != group_id
        {
            return Err(ArenaError::Invalid(
                "partial, corrupt or incompatible group envelope",
            ));
        }
        record.validate()?;
        Ok(record)
    }

    /// Enumerate canonical publication filenames without retaining any records.
    /// A temporary publication file is uncommitted and will be regenerated on resume.
    pub fn committed_ids(directory: &Path) -> Result<Vec<u64>, ArenaError> {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(stem) = name.strip_prefix("group-") {
                let id = stem
                    .strip_suffix(".json")
                    .ok_or(ArenaError::Invalid("invalid group filename"))?;
                let group_id = id
                    .parse::<u64>()
                    .map_err(|_| ArenaError::Invalid("invalid group filename"))?;
                if id != format!("{group_id:020}") {
                    return Err(ArenaError::Invalid(
                        "noncanonical or duplicate group filename",
                    ));
                }
                ids.push(group_id);
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Accept complete groups in any execution order and canonicalize reduction order.
    /// For large studies use committed_ids and load one record at a time.
    pub fn load_all(directory: &Path, study_hash: &str) -> Result<Vec<Self>, ArenaError> {
        Self::committed_ids(directory)?
            .into_iter()
            .map(|id| Self::load(directory, study_hash, id))
            .collect()
    }
}

fn labelled_hash(label: &[u8], study: &str, seed: u64) -> blake3::Hasher {
    let mut hash = blake3::Hasher::new();
    hash.update(label);
    hash.update(&seed.to_le_bytes());
    hash.update(&(study.len() as u64).to_le_bytes());
    hash.update(study.as_bytes());
    hash
}

fn hash_word(hash: &blake3::Hasher) -> u64 {
    let digest = hash.finalize();
    let mut word = [0; 8];
    word.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_le_bytes(word)
}

pub fn deck_for_group(study: &str, seed: u64, group_id: u64) -> Deck {
    let hash = labelled_hash(b"rinnegan-paired-deck-v1\0", study, seed);
    Deck::shuffled(hash_word(&hash), group_id)
}

/// Random access means a divergence in one seat never advances another seat.
/// Arm and agent identity are deliberately excluded from the label.
pub fn strategy_draw(
    study: &str,
    seed: u64,
    group_id: u64,
    rotation: u8,
    seat: Seat,
    ordinal: u64,
) -> f64 {
    let mut hash = labelled_hash(b"rinnegan-paired-strategy-v1\0", study, seed);
    hash.update(&group_id.to_le_bytes());
    hash.update(&[rotation, seat.index() as u8]);
    hash.update(&ordinal.to_le_bytes());
    (hash_word(&hash) >> 11) as f64 / (1_u64 << 53) as f64
}

fn sample_action(
    actions: &[Action],
    probabilities: &[f64],
    draw: f64,
) -> Result<Action, ArenaError> {
    if actions.len() != probabilities.len()
        || actions.is_empty()
        || probabilities
            .iter()
            .any(|probability| !probability.is_finite() || *probability < 0.0)
        || (probabilities.iter().sum::<f64>() - 1.0).abs() > 1e-12
    {
        return Err(ArenaError::Invalid("invalid action distribution"));
    }
    let mut cumulative = 0.0;
    let mut last_positive = None;
    for (&action, &probability) in actions.iter().zip(probabilities) {
        if probability > 0.0 {
            last_positive = Some(action);
        }
        cumulative += probability;
        if draw < cumulative {
            return Ok(action);
        }
    }
    last_positive.ok_or(ArenaError::Invalid("empty action support"))
}

/// Immutable policies and model are borrowed and shared between hands.
pub struct Arena<'a> {
    rules: &'a ValidatedRules,
    model: &'a VerifiedArtifact,
    study_id: String,
    study_hash: String,
    deck_seed: u64,
    strategy_seed: u64,
    candidate: Agent<'a>,
    incumbent: Agent<'a>,
    candidate_opponents: [Agent<'a>; 5],
    incumbent_opponents: [Agent<'a>; 5],
    focal_count: u8,
}

impl<'a> Arena<'a> {
    #[expect(clippy::too_many_arguments, reason = "explicit frozen study binding")]
    pub fn new(
        rules: &'a ValidatedRules,
        model: &'a VerifiedArtifact,
        study_id: &str,
        study_hash: &str,
        deck_seed: u64,
        strategy_seed: u64,
        candidate: Agent<'a>,
        incumbent: Agent<'a>,
        opponents: [Agent<'a>; 5],
    ) -> Result<Self, ArenaError> {
        if study_id.is_empty()
            || !is_digest(study_hash)
            || rules.big_blind() != 100
            || rules.seats() != Seat::ORDER
            || rules.stack_chips() != 10_000
        {
            return Err(ArenaError::Invalid("incompatible frozen study or rules"));
        }
        let arena = Self {
            rules,
            model,
            study_id: study_id.to_owned(),
            study_hash: study_hash.to_owned(),
            deck_seed,
            strategy_seed,
            candidate,
            incumbent,
            candidate_opponents: opponents,
            incumbent_opponents: opponents,
            focal_count: 1,
        };
        arena.check_agents([candidate, incumbent].into_iter().chain(opponents))?;
        Ok(arena)
    }

    pub const fn deck_seed(&self) -> u64 {
        self.deck_seed
    }

    pub const fn strategy_seed(&self) -> u64 {
        self.strategy_seed
    }

    /// Diagnostic studies can freeze distinct opponent seats in the two arms.
    /// Ordinary substitutions retain the same five opponents.
    pub fn with_opponents_by_arm(
        mut self,
        candidate: [Agent<'a>; 5],
        incumbent: [Agent<'a>; 5],
    ) -> Result<Self, ArenaError> {
        self.check_agents(candidate.into_iter().chain(incumbent))?;
        self.candidate_opponents = candidate;
        self.incumbent_opponents = incumbent;
        self.focal_count = 1;
        Ok(self)
    }

    /// Three focal policies at alternating seats, with the opposite agent in
    /// the remaining positions. Arms swap all six assignments.
    pub fn with_team(self) -> Result<Self, ArenaError> {
        let candidate = self.candidate;
        let incumbent = self.incumbent;
        let mut arena = self.with_opponents_by_arm(
            [incumbent, candidate, incumbent, candidate, incumbent],
            [candidate, incumbent, candidate, incumbent, candidate],
        )?;
        arena.focal_count = 3;
        Ok(arena)
    }

    fn check_agents(&self, agents: impl IntoIterator<Item = Agent<'a>>) -> Result<(), ArenaError> {
        for agent in agents {
            if let Agent::Blueprint(blueprint) = agent {
                blueprint.check_environment(self.rules, self.model)?;
            }
        }
        Ok(())
    }

    fn seats(&self, rotation: usize, arm: usize) -> [Agent<'a>; SEAT_COUNT] {
        let (focal, opponents) = if arm == 0 {
            (self.candidate, self.candidate_opponents)
        } else {
            (self.incumbent, self.incumbent_opponents)
        };
        std::array::from_fn(|seat| {
            let index = (seat + SEAT_COUNT - rotation) % SEAT_COUNT;
            if index == 0 {
                focal
            } else {
                opponents[index - 1]
            }
        })
    }

    pub fn play_group(&self, group_id: u64, keep_trace: bool) -> Result<GroupRecord, ArenaError> {
        let deck = deck_for_group(&self.study_id, self.deck_seed, group_id);
        let deal = deck.deal();
        let mut pairs = Vec::with_capacity(SEAT_COUNT);
        for rotation in 0..SEAT_COUNT {
            let candidate = self.play_with_deal(
                &deal,
                group_id,
                rotation as u8,
                0,
                self.seats(rotation, 0),
                keep_trace,
            )?;
            let incumbent = self.play_with_deal(
                &deal,
                group_id,
                rotation as u8,
                1,
                self.seats(rotation, 1),
                keep_trace,
            )?;
            pairs.push(RotationPair {
                rotation: rotation as u8,
                candidate,
                incumbent,
            });
        }
        let group = GroupRecord {
            study_hash: self.study_hash.clone(),
            group_id,
            deck_digest: blake3::hash(&deck.ids()).to_hex().to_string(),
            focal_count: self.focal_count,
            pairs: pairs
                .try_into()
                .map_err(|_| ArenaError::Invalid("missing rotation"))?,
        };
        group.validate()?;
        Ok(group)
    }

    pub fn play_hand(
        &self,
        group_id: u64,
        rotation: u8,
        arm: usize,
        agents: [Agent<'a>; SEAT_COUNT],
        keep_trace: bool,
    ) -> Result<HandRecord, ArenaError> {
        self.check_agents(agents)?;
        let deck = deck_for_group(&self.study_id, self.deck_seed, group_id);
        self.play_with_deal(&deck.deal(), group_id, rotation, arm, agents, keep_trace)
    }

    fn play_with_deal(
        &self,
        deal: &Deal,
        group_id: u64,
        rotation: u8,
        arm: usize,
        agents: [Agent<'a>; SEAT_COUNT],
        keep_trace: bool,
    ) -> Result<HandRecord, ArenaError> {
        if usize::from(rotation) >= SEAT_COUNT || arm > 1 {
            return Err(ArenaError::Invalid("invalid arm or rotation"));
        }
        let context = HandContext::new(format!("paired-{group_id}-{rotation}"), deal.clone())?;
        let mut state = PublicState::with_context(self.rules, &context)?;
        let mut ordinals = [0_u64; SEAT_COUNT];
        let mut coverage = Vec::new();
        let seat_names = agents.map(Agent::identity);
        loop {
            match &state.snapshot().phase {
                Phase::Betting { actor } => {
                    let actor = *actor;
                    let seat = actor.index();
                    let query = VisibleQuery::from_hand(&state, &context)?;
                    let agent = agents[seat];
                    let (actions, probabilities) = if let Agent::Blueprint(blueprint) = agent {
                        let lookup = blueprint.lookup(&query, self.rules, self.model)?;
                        if is_focal(usize::from(rotation), seat, self.focal_count)
                            && let (Some(candidate), Some(incumbent)) =
                                (self.candidate.blueprint(), self.incumbent.blueprint())
                        {
                            let (actual, other) = if arm == 0 {
                                (candidate, incumbent)
                            } else {
                                (incumbent, candidate)
                            };
                            if actual.digest() == blueprint.digest() {
                                let shadow = other.lookup(&query, self.rules, self.model)?;
                                let (candidate, incumbent) = if arm == 0 {
                                    (&lookup, &shadow)
                                } else {
                                    (&shadow, &lookup)
                                };
                                coverage.push(CoverageObservation::new(
                                    &query, &state, candidate, incumbent, arm,
                                )?);
                            }
                        }
                        (lookup.actions, lookup.probabilities)
                    } else {
                        let menu = MenuId::SmallV1
                            .generate(&state, actor)
                            .map_err(LookupError::from)?;
                        let rule = match agent {
                            Agent::Rule(rule) => rule,
                            Agent::Restricted(rules) => rules[seat],
                            Agent::Blueprint(_) => unreachable!(),
                        };
                        let probabilities = rule.probabilities(&query, menu.actions())?;
                        (menu.actions().to_vec(), probabilities)
                    };
                    let action = if actions.len() == 1 {
                        sample_action(&actions, &probabilities, 0.0)?
                    } else {
                        let draw = strategy_draw(
                            &self.study_id,
                            self.strategy_seed,
                            group_id,
                            rotation,
                            actor,
                            ordinals[seat],
                        );
                        ordinals[seat] += 1;
                        sample_action(&actions, &probabilities, draw)?
                    };
                    if !legal_actions(&state, actor)?.contains(action) {
                        return Err(ArenaError::Invalid("illegal selected action"));
                    }
                    state = apply(&state, actor, action)?;
                }
                Phase::Chance { .. } => state = reveal_next(&state, &context)?,
                Phase::Showdown => state = settle(&state, &context)?,
                Phase::Terminal { settlement } => {
                    if settlement.utilities.iter().sum::<i64>() != 0
                        || settlement
                            .final_stacks
                            .iter()
                            .map(|chips| chips.get())
                            .sum::<u64>()
                            != 60_000
                    {
                        return Err(ArenaError::Invalid("terminal chip conservation"));
                    }
                    let history = &state.snapshot().history;
                    let record = HandRecord {
                        utilities: settlement.utilities,
                        seats: seat_names,
                        transcript_digest: digest(history)?,
                        coverage,
                        trace: keep_trace.then(|| history.clone()),
                    };
                    record.validate()?;
                    return Ok(record);
                }
            }
        }
    }
}
