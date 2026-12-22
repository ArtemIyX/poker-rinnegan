//! Read-only progression diagnostics, independent of play and promotion gates.
use std::{io::BufRead, mem::size_of, num::NonZeroU64};

use rinnegan_abstraction::{MenuId, artifact::VerifiedArtifact};
use rinnegan_cards::{Stream, StreamDomain, deal};
use rinnegan_game::{
    Action, HandContext, Phase, PublicEvent, PublicState, Street, ValidatedRules, apply,
    reveal_next, settle,
};
use rinnegan_store::policy::{DecisionKey, street_index};
use serde::{Deserialize, Serialize};

use crate::{
    Blueprint, LookupError, VisibleQuery,
    probes::{Category, PotCategory, StackPotRatio, preflop_category, stack_pot_ratio},
};

pub const VERSION: &str = "coverage-progression-v1";
pub const MASTER_SEED: u64 = 23505;
pub const HANDS_PER_STRATUM: u64 = 1024;
pub const ARENA_BYTES: usize = 512 * 1024 * 1024;
pub const ANALYSIS_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorpusStratum {
    Limped,
    SingleRaised,
    MultiRaised,
    PassiveCheckDown,
}

impl CorpusStratum {
    pub const ALL: [Self; 4] = [
        Self::Limped,
        Self::SingleRaised,
        Self::MultiRaised,
        Self::PassiveCheckDown,
    ];

    pub fn seed(self) -> u64 {
        self.seed_for(VERSION, MASTER_SEED)
    }

    pub fn seed_for(self, domain: &str, master_seed: u64) -> u64 {
        let mut hasher = blake3::Hasher::new();
        hasher.update(domain.as_bytes());
        hasher.update(&master_seed.to_le_bytes());
        hasher.update(&[self as u8]);
        u64::from_le_bytes(hasher.finalize().as_bytes()[..8].try_into().unwrap())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupplementalHand {
    pub stratum: CorpusStratum,
    pub hand: u64,
    pub achieved: PotCategory,
    pub all_in: bool,
    pub early_termination: bool,
    pub queries: Vec<VisibleQuery>,
    pub terminal_history: Vec<PublicEvent>,
}

pub fn supplemental_hand(
    rules: &ValidatedRules,
    stratum: CorpusStratum,
    hand: u64,
) -> Result<SupplementalHand, LookupError> {
    supplemental_hand_for(
        rules,
        stratum,
        hand,
        VERSION,
        MASTER_SEED,
        HANDS_PER_STRATUM,
    )
}

pub(crate) fn supplemental_hand_for(
    rules: &ValidatedRules,
    stratum: CorpusStratum,
    hand: u64,
    domain: &str,
    master_seed: u64,
    hands_per_stratum: u64,
) -> Result<SupplementalHand, LookupError> {
    if hand >= hands_per_stratum {
        return Err(LookupError::Capacity);
    }
    let seed = stratum.seed_for(domain, master_seed);
    supplemental_hand_with_seeds(rules, stratum, hand, domain, (seed, seed))
}

pub(crate) fn supplemental_hand_with_seeds(
    rules: &ValidatedRules,
    stratum: CorpusStratum,
    hand: u64,
    domain: &str,
    (deck_seed, action_seed): (u64, u64),
) -> Result<SupplementalHand, LookupError> {
    let context = HandContext::new(domain, deal(deck_seed, hand))?;
    let mut state = PublicState::with_context(rules, &context)?;
    let mut stream = Stream::new(action_seed, hand, StreamDomain::Arena);
    let mut queries = Vec::new();
    let mut raises = 0;
    let mut calls = 0;
    let mut all_in = false;
    let mut early_termination = false;
    let target = match stratum {
        CorpusStratum::SingleRaised => 1,
        CorpusStratum::MultiRaised => 2,
        _ => 0,
    };
    loop {
        match state.snapshot().phase {
            Phase::Betting { actor } => {
                let snapshot = state.snapshot();
                let preflop = snapshot.street == Street::Preflop;
                queries.push(VisibleQuery::from_hand(&state, &context)?);
                let menu = MenuId::SmallV1.generate(&state, actor)?;
                let actions = menu.actions();
                let passive = actions
                    .iter()
                    .copied()
                    .find(|a| matches!(a, Action::Call | Action::Check))
                    .unwrap_or(actions[0]);
                let action = if menu.is_forced() {
                    actions[0]
                } else if preflop && raises < target {
                    actions
                        .iter()
                        .copied()
                        .filter_map(|action| match action {
                            Action::RaiseTo(chips) => Some((chips.get(), action)),
                            _ => None,
                        })
                        .min_by_key(|(chips, _)| *chips)
                        .map_or(passive, |(_, action)| action)
                } else if preflop
                    || stratum == CorpusStratum::PassiveCheckDown
                    || !stream.next_u64().is_multiple_of(4)
                {
                    passive
                } else {
                    let bound = NonZeroU64::new(actions.len() as u64)
                        .ok_or(LookupError::Invalid("empty action menu"))?;
                    actions[stream.bounded(bound) as usize]
                };
                if preflop {
                    raises += usize::from(matches!(action, Action::RaiseTo(_)));
                    calls += usize::from(action == Action::Call);
                }
                let starting_stack = snapshot.stacks[actor.index()];
                state = apply(&state, actor, action)?;
                all_in |= state
                    .snapshot()
                    .history
                    .iter()
                    .rev()
                    .find_map(|event| match event {
                        PublicEvent::Action(action) => Some(action.transfer == starting_stack),
                        _ => None,
                    })
                    .unwrap_or(false);
                early_termination |= matches!(state.snapshot().phase, Phase::Terminal { .. })
                    && state.snapshot().street != Street::River;
            }
            Phase::Chance { .. } => state = reveal_next(&state, &context)?,
            Phase::Showdown => state = settle(&state, &context)?,
            Phase::Terminal { .. } => {
                let achieved = match (raises, calls) {
                    (0, 0) => PotCategory::Unopened,
                    (0, _) => PotCategory::Limped,
                    (1, _) => PotCategory::SingleRaised,
                    _ => PotCategory::MultiRaised,
                };
                return Ok(SupplementalHand {
                    stratum,
                    hand,
                    achieved,
                    all_in,
                    early_termination,
                    queries,
                    terminal_history: state.snapshot().history.clone(),
                });
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Classification {
    pub index: usize,
    pub query_digest: String,
    pub semantic_key: Option<String>,
    pub street: usize,
    pub seat: usize,
    pub stratum: Option<CorpusStratum>,
    pub achieved: Option<PotCategory>,
    pub pot_category: PotCategory,
    pub stack_pot_ratio: Option<StackPotRatio>,
    pub category: Category,
    pub error: Option<String>,
    pub bucket: Option<u16>,
    pub sibling_buckets: Vec<(u16, bool)>,
    /// Zero-based index of the first edge absent from every stored path.
    pub first_missing_edge: Option<usize>,
    /// The public prefix exists, but no row represents this actor's decision.
    pub missing_decision: bool,
}

fn digest(value: &impl Serialize) -> Result<String, LookupError> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| LookupError::Invalid("semantic serialization"))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

pub fn diagnose(
    blueprint: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    query: &VisibleQuery,
    index: usize,
    stratum: Option<CorpusStratum>,
    achieved: Option<PotCategory>,
) -> Result<(Classification, Option<DecisionKey>), LookupError> {
    let lookup = blueprint.lookup(query, rules, model);
    let mut result = Classification {
        index,
        query_digest: digest(query)?,
        semantic_key: None,
        street: street_index(query.street),
        seat: query.actor.index(),
        stratum,
        achieved,
        pot_category: preflop_category(query),
        stack_pot_ratio: None,
        category: Category::Invalid,
        error: None,
        bucket: None,
        sibling_buckets: Vec::new(),
        first_missing_edge: None,
        missing_decision: false,
    };
    let lookup = match lookup {
        Ok(lookup) => lookup,
        Err(LookupError::OffTree(_)) => {
            result.category = Category::OffTree;
            return Ok((result, None));
        }
        Err(
            error @ (LookupError::Invalid(_)
            | LookupError::Card(_)
            | LookupError::Game(_)
            | LookupError::Observation(_)),
        ) => {
            result.error = Some(error.to_string());
            return Ok((result, None));
        }
        Err(error) => return Err(error),
    };
    result.category = lookup.category.into();
    let (state, path, input) = query.replay(rules, blueprint.limits().max_path)?;
    result.stack_pot_ratio = Some(stack_pot_ratio(query, &state));
    if let Some(key) = &lookup.key {
        // Verify the visible replay and direct artifact assignment independently of the lookup result.
        if key.path != path || model.assign(&input)?.bucket != key.bucket {
            return Err(LookupError::Invalid("artifact assignment mismatch"));
        }
        result.semantic_key = Some(digest(&(key, &lookup.actions))?);
        result.bucket = Some(key.bucket);
        result.sibling_buckets = blueprint.sibling_buckets(key)?;
        match result.category {
            Category::UnseenHistory if result.sibling_buckets.is_empty() => {
                if key.path.is_empty() || blueprint.contains_prefix(&key.path)? {
                    result.missing_decision = true;
                } else {
                    // Prefix existence is monotone in depth; locate the first absent edge.
                    let mut low = 1;
                    let mut high = key.path.len();
                    while low < high {
                        let mid = low + (high - low) / 2;
                        if blueprint.contains_prefix(&key.path[..mid])? {
                            low = mid + 1;
                        } else {
                            high = mid;
                        }
                    }
                    result.first_missing_edge = Some(low - 1);
                }
            }
            Category::UnseenBucket
                if !result.sibling_buckets.is_empty()
                    && !result
                        .sibling_buckets
                        .iter()
                        .any(|&(bucket, _)| bucket == key.bucket) => {}
            Category::Exact if result.sibling_buckets.contains(&(key.bucket, false)) => {}
            Category::UndefinedAverage if result.sibling_buckets.contains(&(key.bucket, true)) => {}
            _ => {
                return Err(LookupError::Invalid(
                    "classification and sibling rows disagree",
                ));
            }
        }
    }
    Ok((result, lookup.key))
}

/// Deterministic bounded sample, validated against the independent sequential decoder.
#[derive(Default)]
pub struct PrefixAudit {
    samples: Vec<(DecisionKey, Classification)>,
}

impl PrefixAudit {
    pub fn record(&mut self, key: Option<DecisionKey>, result: &Classification) {
        if let Some(key) = key
            && self.samples.len() < 64
            && (result.index < 16 || result.index.is_multiple_of(2048))
        {
            self.samples.push((key, result.clone()));
        }
    }

    pub fn validate(&self, blueprint: &Blueprint) -> Result<usize, LookupError> {
        let mut matched_depths = vec![0; self.samples.len()];
        let mut siblings = vec![Vec::new(); self.samples.len()];
        blueprint.scan_rows(|row| {
            for (i, (key, _)) in self.samples.iter().enumerate() {
                if matched_depths[i] < key.path.len() {
                    let depth = row
                        .key
                        .path
                        .iter()
                        .zip(&key.path)
                        .take_while(|(a, b)| a == b)
                        .count();
                    matched_depths[i] = matched_depths[i].max(depth);
                }
                if row.key.path == key.path
                    && row.key.actor == key.actor
                    && row.key.street == key.street
                {
                    siblings[i].push((row.key.bucket, row.undefined_average));
                }
            }
        })?;
        for (i, (key, result)) in self.samples.iter().enumerate() {
            let depth = matched_depths[i];
            if siblings[i] != result.sibling_buckets
                || (result.category == Category::UnseenHistory
                    && (result.first_missing_edge != (depth < key.path.len()).then_some(depth)
                        || result.missing_decision != (depth == key.path.len())))
            {
                return Err(LookupError::Invalid(
                    "prefix search differs from sequential scan",
                ));
            }
        }
        Ok(self.samples.len())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub attempts: u64,
    pub exact: u64,
    pub undefined_average: u64,
    pub unseen_bucket: u64,
    pub missing_edge: u64,
    pub missing_decision: u64,
    pub forced: u64,
    pub off_tree: u64,
    pub invalid: u64,
}

impl Counts {
    pub fn record(&mut self, result: &Classification) -> Result<(), LookupError> {
        match result.category {
            Category::Exact => self.exact += 1,
            Category::UndefinedAverage => self.undefined_average += 1,
            Category::UnseenBucket => self.unseen_bucket += 1,
            Category::UnseenHistory
                if result.first_missing_edge.is_some() && !result.missing_decision =>
            {
                self.missing_edge += 1
            }
            Category::UnseenHistory
                if result.first_missing_edge.is_none() && result.missing_decision =>
            {
                self.missing_decision += 1
            }
            Category::Forced => self.forced += 1,
            Category::OffTree => self.off_tree += 1,
            Category::Invalid if result.error.is_some() => self.invalid += 1,
            _ => {
                return Err(LookupError::Invalid(
                    "diagnostic classifications do not reconcile",
                ));
            }
        }
        self.attempts += 1;
        Ok(())
    }

    pub fn rates(&self) -> Rates {
        let history = self.exact + self.unseen_bucket;
        let eligible = self.exact + self.unseen_bucket + self.missing_edge + self.missing_decision;
        let nonforced = eligible + self.undefined_average;
        let fraction = |n, d| (d > 0).then(|| n as f64 / d as f64);
        Rates {
            exact: fraction(self.exact, eligible),
            exact_denominator: eligible,
            history: fraction(history, eligible),
            history_denominator: eligible,
            conditional_bucket: fraction(self.exact, history),
            conditional_bucket_denominator: history,
            fallback_exposure: fraction(nonforced - self.exact, nonforced),
            fallback_denominator: nonforced,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Rates {
    pub exact: Option<f64>,
    pub exact_denominator: u64,
    pub history: Option<f64>,
    pub history_denominator: u64,
    pub conditional_bucket: Option<f64>,
    pub conditional_bucket_denominator: u64,
    pub fallback_exposure: Option<f64>,
    pub fallback_denominator: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub version: String,
    pub artifact: [u8; 32],
    pub rules: [u8; 32],
    pub menu: [u8; 32],
}

impl Binding {
    pub fn new(blueprint: &Blueprint) -> Self {
        let identity = blueprint.metadata().source.identity;
        Self {
            version: VERSION.to_owned(),
            artifact: identity.artifact,
            rules: identity.rules,
            menu: identity.menu,
        }
    }
}

fn eligible(category: Category) -> bool {
    matches!(
        category,
        Category::Exact | Category::UnseenHistory | Category::UnseenBucket
    )
}

fn parse_key(result: &Classification) -> Result<[u8; 32], LookupError> {
    let hash: blake3::Hash = result
        .semantic_key
        .as_deref()
        .ok_or(LookupError::Invalid("missing semantic key"))?
        .parse()
        .map_err(|_| LookupError::Invalid("invalid semantic key digest"))?;
    Ok(*hash.as_bytes())
}

fn bounded_push<T>(items: &mut Vec<T>, limit: usize, item: T) -> Result<(), LookupError> {
    if items.len() >= limit {
        return Err(LookupError::Capacity);
    }
    if items.len() == items.capacity() {
        items
            .try_reserve_exact((limit - items.len()).min(4096))
            .map_err(|_| LookupError::Capacity)?;
    }
    items.push(item);
    Ok(())
}

#[derive(Default)]
pub struct DistinctKeys {
    entries: Vec<(u8, u8, [u8; 32], u8)>,
}

#[derive(Debug, Default, Serialize)]
pub struct DistinctCounts {
    pub all_by_street_seat: [[usize; 6]; 4],
    pub eligible_by_street_seat: [[usize; 6]; 4],
    pub exact_by_street_seat: [[usize; 6]; 4],
}

impl DistinctKeys {
    pub fn record(&mut self, result: &Classification) -> Result<(), LookupError> {
        if result.semantic_key.is_some() {
            let category = if result.category == Category::Exact {
                2
            } else if eligible(result.category) {
                1
            } else {
                0
            };
            bounded_push(
                &mut self.entries,
                ANALYSIS_BYTES / size_of::<(u8, u8, [u8; 32], u8)>(),
                (
                    result.street as u8,
                    result.seat as u8,
                    parse_key(result)?,
                    category,
                ),
            )?;
        }
        Ok(())
    }

    pub fn allocated_bytes(&self) -> usize {
        self.entries.capacity() * size_of::<(u8, u8, [u8; 32], u8)>()
    }

    pub fn finish(mut self) -> Result<DistinctCounts, LookupError> {
        self.entries.sort_unstable();
        self.entries.dedup();
        let mut counts = DistinctCounts::default();
        let mut prior = None;
        for (street, seat, hash, status) in self.entries {
            if prior == Some((street, seat, hash)) {
                return Err(LookupError::Invalid(
                    "inconsistent classification of semantic key",
                ));
            }
            prior = Some((street, seat, hash));
            let (street, seat) = (usize::from(street), usize::from(seat));
            counts.all_by_street_seat[street][seat] += 1;
            counts.eligible_by_street_seat[street][seat] += usize::from(status != 0);
            counts.exact_by_street_seat[street][seat] += usize::from(status == 2);
        }
        Ok(counts)
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Transitions {
    pub attempts: u64,
    pub ineligible: u64,
    pub matched: u64,
    pub gained: u64,
    pub lost: u64,
    pub exact_both: u64,
    pub nonexact_both: u64,
    pub distinct_new_exact: [usize; 4],
    pub distinct_lost_exact: [usize; 4],
    pub distinct_common_exact: [usize; 4],
    pub common_exact_seats: [[bool; 6]; 4],
    pub analysis_allocated_bytes: usize,
    pub gained_by_street_seat: [[u64; 6]; 4],
    pub lost_by_street_seat: [[u64; 6]; 4],
}

fn required_line(reader: &mut impl BufRead, buffer: &mut String) -> Result<bool, LookupError> {
    use std::io::Read;
    buffer.clear();
    let bytes = reader
        .take((MAX_LINE_BYTES + 1) as u64)
        .read_line(buffer)
        .map_err(crate::BlueprintError::from)?;
    if bytes == 0 {
        return Ok(false);
    }
    if bytes > MAX_LINE_BYTES || !buffer.ends_with('\n') {
        return Err(LookupError::Invalid(
            "oversized or truncated diagnostic record",
        ));
    }
    Ok(true)
}

pub fn read_line<T: serde::de::DeserializeOwned>(
    reader: &mut impl BufRead,
    buffer: &mut String,
) -> Result<Option<T>, LookupError> {
    if required_line(reader, buffer)? {
        Ok(Some(
            serde_json::from_str(buffer).map_err(crate::BlueprintError::from)?,
        ))
    } else {
        Ok(None)
    }
}

/// Compare receipt streams without opening two policies or retaining observations.
/// Distinct-key storage is explicitly capped and exact on the admitted workload.
pub fn transitions(
    mut before: impl BufRead,
    mut after: impl BufRead,
) -> Result<Transitions, LookupError> {
    let mut left = String::new();
    let mut right = String::new();
    let binding: Binding = read_line(&mut before, &mut left)?
        .ok_or(LookupError::Invalid("missing receipt binding"))?;
    if binding.version != VERSION || read_line(&mut after, &mut right)? != Some(binding) {
        return Err(LookupError::Incompatible("diagnostic bindings"));
    }
    let mut result = Transitions::default();
    let mut gained = Vec::<(usize, [u8; 32])>::new();
    let mut lost = Vec::<(usize, [u8; 32])>::new();
    let mut common = Vec::<(usize, [u8; 32])>::new();
    let limit = ANALYSIS_BYTES / (3 * size_of::<(usize, [u8; 32])>());
    loop {
        let a: Option<Classification> = read_line(&mut before, &mut left)?;
        let b: Option<Classification> = read_line(&mut after, &mut right)?;
        let (a, b) = match (a, b) {
            (Some(a), Some(b)) => (a, b),
            (None, None) => break,
            _ => return Err(LookupError::Incompatible("diagnostic receipt lengths")),
        };
        if a.index as u64 != result.attempts
            || a.index != b.index
            || a.query_digest != b.query_digest
            || a.semantic_key != b.semantic_key
            || a.street != b.street
            || a.seat != b.seat
            || a.stratum != b.stratum
            || a.achieved != b.achieved
            || a.pot_category != b.pot_category
            || a.stack_pot_ratio != b.stack_pot_ratio
            || a.bucket != b.bucket
            || a.street >= 4
            || a.seat >= 6
        {
            return Err(LookupError::Incompatible("matched semantic queries"));
        }
        result.attempts += 1;
        if matches!(a.category, Category::Invalid | Category::Incompatible)
            || matches!(b.category, Category::Invalid | Category::Incompatible)
        {
            return Err(LookupError::Incompatible("invalid matched query"));
        }
        if !eligible(a.category) || !eligible(b.category) {
            result.ineligible += 1;
            continue;
        }
        result.matched += 1;
        let exact_a = a.category == Category::Exact;
        let exact_b = b.category == Category::Exact;
        match (exact_a, exact_b) {
            (true, true) => {
                result.exact_both += 1;
                result.common_exact_seats[a.street][a.seat] = true;
                bounded_push(&mut common, limit, (a.street, parse_key(&a)?))?;
            }
            (false, false) => result.nonexact_both += 1,
            _ => {
                let hash = parse_key(&a)?;
                let entries = if exact_b {
                    result.gained += 1;
                    result.gained_by_street_seat[a.street][a.seat] += 1;
                    &mut gained
                } else {
                    result.lost += 1;
                    result.lost_by_street_seat[a.street][a.seat] += 1;
                    &mut lost
                };
                bounded_push(entries, limit, (a.street, hash))?;
            }
        }
    }
    result.analysis_allocated_bytes =
        (gained.capacity() + lost.capacity() + common.capacity()) * size_of::<(usize, [u8; 32])>();
    for (entries, totals) in [
        (&mut gained, &mut result.distinct_new_exact),
        (&mut lost, &mut result.distinct_lost_exact),
        (&mut common, &mut result.distinct_common_exact),
    ] {
        entries.sort_unstable();
        entries.dedup();
        for &(street, _) in entries.iter() {
            totals[street] += 1;
        }
    }
    Ok(result)
}
