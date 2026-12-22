//! Candidate-independent diagnostic agents, strategy probes and coverage.
use std::collections::{BTreeMap, BTreeSet};

use rinnegan_abstraction::{MenuId, artifact::VerifiedArtifact};
use rinnegan_cards::{Card, Stream, StreamDomain, deal};
use rinnegan_game::{
    Action, HandContext, Phase, PublicEvent, PublicState, Seat, Street, ValidatedRules, apply,
    legal_actions, reveal_next,
};
use rinnegan_store::policy::{LookupCategory, street_index};
use serde::{Deserialize, Serialize};

use crate::{Blueprint, Lookup, LookupError, VisibleQuery, codec::total_variation};

pub const DIAGNOSTIC_SEED: u64 = 23005;
pub const DIAGNOSTIC_HANDS: u64 = 1024;
pub const ATTACKER_FIT_SEED: u64 = 23006;
pub const ATTACKER_FIT_HANDS: u64 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticRule {
    Passive,
    Uniform,
    Aggressive,
    PositionAware,
}

impl DiagnosticRule {
    pub fn probabilities(
        self,
        query: &VisibleQuery,
        actions: &[Action],
    ) -> Result<Vec<f64>, LookupError> {
        if actions.is_empty() {
            return Err(LookupError::Invalid("empty diagnostic menu"));
        }
        let passive = || {
            actions
                .iter()
                .position(|action| matches!(action, Action::Check | Action::Call))
        };
        let largest_raise = || {
            actions
                .iter()
                .enumerate()
                .filter_map(|(i, action)| match action {
                    Action::RaiseTo(chips) => Some((i, chips.get())),
                    _ => None,
                })
                .max_by_key(|&(_, chips)| chips)
                .map(|(i, _)| i)
        };
        let mut weights = vec![0.0; actions.len()];
        let preferred = match self {
            Self::Uniform => return Ok(vec![1.0 / actions.len() as f64; actions.len()]),
            Self::Passive => passive(),
            Self::Aggressive => largest_raise().or_else(passive),
            Self::PositionAware => {
                let [a, b] = query.hole_cards;
                let high = a.rank().max(b.rank());
                let low = a.rank().min(b.rank());
                let late = matches!(query.actor, Seat::Btn | Seat::Co);
                if query.street == Street::Preflop {
                    let strong = (a.rank() == b.rank() && high >= 6)
                        || (high >= 11 && low >= 9)
                        || (late && high >= 10 && low >= 7 && a.suit() == b.suit());
                    if strong {
                        // Use the smallest available raise, avoiding an unconditional jam.
                        actions
                            .iter()
                            .position(|action| matches!(action, Action::RaiseTo(_)))
                            .or_else(passive)
                    } else if high < 9 && a.rank() != b.rank() {
                        actions
                            .iter()
                            .position(|a| *a == Action::Fold)
                            .or_else(passive)
                    } else {
                        passive()
                    }
                } else {
                    let paired = query
                        .board
                        .iter()
                        .any(|c| c.rank() == a.rank() || c.rank() == b.rank())
                        || a.rank() == b.rank();
                    if paired && late {
                        actions
                            .iter()
                            .position(|action| matches!(action, Action::RaiseTo(_)))
                            .or_else(passive)
                    } else if !paired {
                        actions
                            .iter()
                            .position(|a| *a == Action::Check)
                            .or_else(|| actions.iter().position(|a| *a == Action::Fold))
                            .or_else(passive)
                    } else {
                        passive()
                    }
                }
            }
        };
        weights[preferred.unwrap_or(0)] = 1.0;
        Ok(weights)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Exact,
    UnseenHistory,
    UnseenBucket,
    UndefinedAverage,
    Forced,
    OffTree,
    Incompatible,
    Invalid,
}

impl From<LookupCategory> for Category {
    fn from(category: LookupCategory) -> Self {
        match category {
            LookupCategory::Exact => Self::Exact,
            LookupCategory::UnseenHistory => Self::UnseenHistory,
            LookupCategory::UnseenBucket => Self::UnseenBucket,
            LookupCategory::UndefinedAverage => Self::UndefinedAverage,
            LookupCategory::Forced => Self::Forced,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PotCategory {
    Unopened,
    Limped,
    SingleRaised,
    MultiRaised,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackPotRatio {
    BelowOne,
    OneToThree,
    ThreeToSix,
    SixToTwelve,
    TwelveOrMore,
    Undefined,
}

pub(crate) fn preflop_category(query: &VisibleQuery) -> PotCategory {
    let (mut raises, mut calls) = (0, 0);
    for event in &query.history {
        if let PublicEvent::Action(event) = event
            && event.street == Street::Preflop
        {
            match event.action {
                Action::RaiseTo(_) => raises += 1,
                Action::Call => calls += 1,
                _ => {}
            }
        }
    }
    match (raises, calls) {
        (0, 0) => PotCategory::Unopened,
        (0, _) => PotCategory::Limped,
        (1, _) => PotCategory::SingleRaised,
        _ => PotCategory::MultiRaised,
    }
}

pub(crate) fn stack_pot_ratio(query: &VisibleQuery, state: &PublicState) -> StackPotRatio {
    let snapshot = state.snapshot();
    let actor = query.actor.index();
    let max_other = snapshot
        .stacks
        .iter()
        .enumerate()
        .filter(|&(seat, _)| seat != actor && snapshot.active[seat])
        .map(|(_, chips)| chips.get())
        .max()
        .unwrap_or(0);
    let effective = snapshot.stacks[actor].get().min(max_other);
    let pot = snapshot.pot.get();
    // Exact integer classification of the effective remaining stack / current pot.
    if pot == 0 {
        StackPotRatio::Undefined
    } else if effective < pot {
        StackPotRatio::BelowOne
    } else if u128::from(effective) < 3 * u128::from(pot) {
        StackPotRatio::OneToThree
    } else if u128::from(effective) < 6 * u128::from(pot) {
        StackPotRatio::ThreeToSix
    } else if u128::from(effective) < 12 * u128::from(pot) {
        StackPotRatio::SixToTwelve
    } else {
        StackPotRatio::TwelveOrMore
    }
}

/// Each focal observation records both classifications on the very same query.
/// A matched key digest binds the complete semantic key and ordered menu.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageObservation {
    pub arm: usize,
    pub seat: usize,
    pub street: usize,
    pub pot_category: PotCategory,
    pub stack_pot_ratio: StackPotRatio,
    pub categories: [Category; 2],
    pub matched_exact_key: Option<String>,
}

impl CoverageObservation {
    pub fn new(
        query: &VisibleQuery,
        state: &PublicState,
        candidate: &Lookup,
        incumbent: &Lookup,
        arm: usize,
    ) -> Result<Self, LookupError> {
        if arm > 1 || candidate.actions != incumbent.actions || candidate.key != incumbent.key {
            return Err(LookupError::Incompatible(
                "matched focal key or action ordering",
            ));
        }
        let categories = [candidate.category.into(), incumbent.category.into()];
        let matched_exact_key = if categories == [Category::Exact; 2] {
            let key = candidate
                .key
                .as_ref()
                .ok_or(LookupError::Invalid("missing exact key"))?;
            if key.actor != query.actor || key.street != query.street {
                return Err(LookupError::Invalid("exact key observation mismatch"));
            }
            let bytes = serde_json::to_vec(&(key, &candidate.actions))
                .map_err(|_| LookupError::Invalid("semantic key serialization"))?;
            Some(blake3::hash(&bytes).to_hex().to_string())
        } else {
            None
        };
        Ok(Self {
            arm,
            seat: query.actor.index(),
            street: street_index(query.street),
            pot_category: preflop_category(query),
            stack_pot_ratio: stack_pot_ratio(query, state),
            categories,
            matched_exact_key,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CoverageCounts {
    pub attempts: u64,
    pub exact: u64,
    pub unseen_history: u64,
    pub unseen_bucket: u64,
    pub undefined_average: u64,
    pub forced: u64,
    pub off_tree: u64,
    pub incompatible: u64,
    pub invalid: u64,
}

impl CoverageCounts {
    fn record(&mut self, kind: Category) {
        self.attempts += 1;
        match kind {
            Category::Exact => self.exact += 1,
            Category::UnseenHistory => self.unseen_history += 1,
            Category::UnseenBucket => self.unseen_bucket += 1,
            Category::UndefinedAverage => self.undefined_average += 1,
            Category::Forced => self.forced += 1,
            Category::OffTree => self.off_tree += 1,
            Category::Incompatible => self.incompatible += 1,
            Category::Invalid => self.invalid += 1,
        }
    }

    pub fn coverage(&self) -> Option<f64> {
        let eligible = self.exact + self.unseen_history + self.unseen_bucket;
        (eligible > 0).then(|| self.exact as f64 / eligible as f64)
    }

    pub fn fallback_exposure(&self) -> Option<f64> {
        let fallback = self.unseen_history + self.unseen_bucket + self.undefined_average;
        let nonforced = self.exact + fallback;
        (nonforced > 0).then(|| fallback as f64 / nonforced as f64)
    }

    pub fn reconciles(&self) -> bool {
        self.attempts
            == self.exact
                + self.unseen_history
                + self.unseen_bucket
                + self.undefined_average
                + self.forced
                + self.off_tree
                + self.incompatible
                + self.invalid
    }

    fn actual_gate(&self) -> bool {
        self.off_tree == 0
            && self.incompatible == 0
            && self.invalid == 0
            && self.exact > self.unseen_history + self.unseen_bucket + self.undefined_average
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Rate {
    pub counts: CoverageCounts,
    pub coverage: Option<f64>,
    pub fallback_exposure: Option<f64>,
}

impl From<CoverageCounts> for Rate {
    fn from(counts: CoverageCounts) -> Self {
        Self {
            coverage: counts.coverage(),
            fallback_exposure: counts.fallback_exposure(),
            counts,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Stratum {
    pub arm: usize,
    pub seat: usize,
    pub street: usize,
    pub pot_category: PotCategory,
    pub stack_pot_ratio: StackPotRatio,
}

#[derive(Clone, Debug, Serialize)]
pub struct StratumReport {
    pub stratum: Stratum,
    pub actual: Rate,
    pub shadow: [Rate; 2],
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MatchedStreet {
    pub distinct_keys: usize,
    pub attempts: u64,
    pub seats: Vec<usize>,
    pub meets_gate: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct CoverageReport {
    pub actual_by_arm_street: [[Rate; 4]; 2],
    pub shadow_by_arm_street: [[[Rate; 2]; 4]; 2],
    pub strata: Vec<StratumReport>,
    pub matched: [MatchedStreet; 4],
    pub matched_gate: bool,
    pub actual_gate: bool,
}

#[derive(Default)]
pub struct CoverageAccumulator {
    actual: [[CoverageCounts; 4]; 2],
    shadow: [[[CoverageCounts; 2]; 4]; 2],
    strata: BTreeMap<Stratum, [CoverageCounts; 2]>,
    keys: [BTreeSet<String>; 4],
    seats: [BTreeSet<usize>; 4],
    attempts: [u64; 4],
}

impl CoverageAccumulator {
    pub fn record(&mut self, observation: &CoverageObservation) -> Result<(), LookupError> {
        let CoverageObservation {
            arm,
            seat,
            street,
            pot_category,
            stack_pot_ratio,
            categories,
            matched_exact_key,
        } = observation;
        let (arm, seat, street) = (*arm, *seat, *street);
        if arm >= 2
            || seat >= 6
            || street >= 4
            || matched_exact_key.is_some() != (*categories == [Category::Exact; 2])
            || matched_exact_key.as_ref().is_some_and(|key| {
                key.len() != 64 || !key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
        {
            return Err(LookupError::Invalid("invalid coverage observation"));
        }
        self.actual[arm][street].record(categories[arm]);
        let entry = self
            .strata
            .entry(Stratum {
                arm,
                seat,
                street,
                pot_category: *pot_category,
                stack_pot_ratio: *stack_pot_ratio,
            })
            .or_default();
        for (i, &category) in categories.iter().enumerate() {
            self.shadow[arm][street][i].record(category);
            entry[i].record(category);
        }
        if let Some(key) = matched_exact_key {
            if self.keys.iter().map(BTreeSet::len).sum::<usize>() >= 1_000_000
                && !self.keys[street].contains(key)
            {
                return Err(LookupError::Capacity);
            }
            self.keys[street].insert(key.clone());
            self.seats[street].insert(seat);
            self.attempts[street] += 1;
        }
        Ok(())
    }

    pub fn finish(self) -> CoverageReport {
        let matched = std::array::from_fn(|street| MatchedStreet {
            distinct_keys: self.keys[street].len(),
            attempts: self.attempts[street],
            seats: self.seats[street].iter().copied().collect(),
            meets_gate: self.keys[street].len() >= 32 && self.seats[street].len() == 6,
        });
        let matched_gate = matched.iter().all(|street| street.meets_gate);
        let actual_gate = self
            .actual
            .iter()
            .flatten()
            .all(CoverageCounts::actual_gate);
        CoverageReport {
            actual_by_arm_street: self.actual.map(|streets| streets.map(Rate::from)),
            shadow_by_arm_street: self
                .shadow
                .map(|streets| streets.map(|counts| counts.map(Rate::from))),
            strata: self
                .strata
                .into_iter()
                .map(|(stratum, counts)| StratumReport {
                    actual: counts[stratum.arm].clone().into(),
                    stratum,
                    shadow: counts.map(Rate::from),
                })
                .collect(),
            matched,
            matched_gate,
            actual_gate,
        }
    }
}

impl CoverageReport {
    pub fn from_observations(
        observations: impl IntoIterator<Item = CoverageObservation>,
    ) -> Result<Self, LookupError> {
        let mut accumulator = CoverageAccumulator::default();
        for observation in observations {
            accumulator.record(&observation)?;
        }
        Ok(accumulator.finish())
    }
}

/// Candidate-independent diagnostic deal and action streams, domain-separated
/// from the Phase 22 corpus and evaluation. Every decision is retained.
pub fn diagnostic_corpus(rules: &ValidatedRules) -> Result<Vec<VisibleQuery>, LookupError> {
    let mut queries = Vec::new();
    for hand in 0..DIAGNOSTIC_HANDS {
        queries.extend(diagnostic_hand(rules, hand)?);
    }
    Ok(queries)
}

/// Generate one original Phase 23 hand with the unchanged frozen streams.
pub fn diagnostic_hand(
    rules: &ValidatedRules,
    hand: u64,
) -> Result<Vec<VisibleQuery>, LookupError> {
    if hand >= DIAGNOSTIC_HANDS {
        return Err(LookupError::Capacity);
    }
    let mut queries = Vec::new();
    let context = HandContext::new("m16-diagnostic-corpus", deal(DIAGNOSTIC_SEED, hand))?;
    let mut state = PublicState::with_context(rules, &context)?;
    // Separate deck and strategy domains; no frozen policy is queried.
    let mut stream = Stream::new(DIAGNOSTIC_SEED, hand, StreamDomain::Arena);
    loop {
        match &state.snapshot().phase {
            Phase::Betting { actor } => {
                let query = VisibleQuery::from_hand(&state, &context)?;
                let menu = MenuId::SmallV1.generate(&state, *actor)?;
                let rule = match hand % 8 {
                    0..=2 => DiagnosticRule::Passive,
                    3..=5 => DiagnosticRule::Uniform,
                    _ => DiagnosticRule::PositionAware,
                };
                let weights = rule.probabilities(&query, menu.actions())?;
                let action = if menu.is_forced() {
                    menu.actions()[0]
                } else {
                    let draw = (stream.next_u64() >> 11) as f64 / (1_u64 << 53) as f64;
                    let mut sum = 0.0;
                    menu.actions()
                        .iter()
                        .copied()
                        .zip(weights.iter())
                        .find_map(|(action, weight)| {
                            sum += weight;
                            (draw < sum).then_some(action)
                        })
                        .unwrap_or_else(|| {
                            menu.actions()[weights.iter().rposition(|&w| w > 0.0).unwrap_or(0)]
                        })
                };
                queries.push(query);
                state = apply(&state, *actor, action)?;
            }
            Phase::Chance { .. } => state = reveal_next(&state, &context)?,
            Phase::Showdown | Phase::Terminal { .. } => break,
        }
    }
    Ok(queries)
}

/// Frozen probes are selected by predicates over legal candidate-independent
/// observations, using the first matching query in canonical corpus order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scenario {
    PremiumOpen,
    WeakEarlyOffsuit,
    BlindDefense,
    Squeeze,
    LimpedPot,
    HeadsUpFlop,
    FiveWayFlop,
    NutDraw,
    PairedBoard,
    DominatedRiver,
    ShortAllIn,
}

impl Scenario {
    pub const ALL: [Self; 11] = [
        Self::PremiumOpen,
        Self::WeakEarlyOffsuit,
        Self::BlindDefense,
        Self::Squeeze,
        Self::LimpedPot,
        Self::HeadsUpFlop,
        Self::FiveWayFlop,
        Self::NutDraw,
        Self::PairedBoard,
        Self::DominatedRiver,
        Self::ShortAllIn,
    ];

    fn matches(self, query: &VisibleQuery, state: &PublicState) -> Result<bool, LookupError> {
        let [a, b] = query.hole_cards;
        let pre = query.street == Street::Preflop;
        let high = a.rank().max(b.rank());
        let low = a.rank().min(b.rank());
        let active = state.snapshot().active.iter().filter(|&&live| live).count();
        let pot_category = preflop_category(query);
        Ok(match self {
            Self::PremiumOpen => {
                pre && pot_category == PotCategory::Unopened
                    && ((high == low && high >= 10) || (high == 12 && low == 11))
            }
            Self::WeakEarlyOffsuit => {
                pre && query.actor == Seat::Utg
                    && a.suit() != b.suit()
                    && high <= 6
                    && low != high
                    && high - low >= 2
            }
            Self::BlindDefense => {
                pre && matches!(query.actor, Seat::Sb | Seat::Bb)
                    && pot_category == PotCategory::SingleRaised
            }
            Self::Squeeze => {
                let mut raised = false;
                let mut called = false;
                for event in &query.history {
                    if let PublicEvent::Action(event) = event {
                        match event.action {
                            Action::RaiseTo(_) => raised = true,
                            Action::Call if raised => called = true,
                            _ => {}
                        }
                    }
                }
                pre && pot_category == PotCategory::SingleRaised
                    && called
                    && legal_actions(state, query.actor)?.can_raise
            }
            Self::LimpedPot => query.street == Street::Flop && pot_category == PotCategory::Limped,
            Self::HeadsUpFlop => query.street == Street::Flop && active == 2,
            Self::FiveWayFlop => query.street == Street::Flop && active == 5,
            Self::NutDraw => {
                matches!(query.street, Street::Flop | Street::Turn)
                    && a.suit() == b.suit()
                    && high == 12
                    && query.board.iter().filter(|c| c.suit() == a.suit()).count() == 2
            }
            Self::PairedBoard => query
                .board
                .iter()
                .enumerate()
                .any(|(i, a)| query.board[i + 1..].iter().any(|b| a.rank() == b.rank())),
            // Top pair with a low kicker on an unpaired board, vulnerable to
            // domination by a higher kicker sharing the same pair.
            Self::DominatedRiver => {
                query.street == Street::River && top_pair_weak_kicker(a, b, &query.board)
            }
            Self::ShortAllIn => legal_actions(state, query.actor)?.can_short_all_in,
        })
    }
}

fn top_pair_weak_kicker(a: Card, b: Card, board: &[Card]) -> bool {
    let highest = board.iter().map(|card| card.rank()).max().unwrap_or(0);
    let ranks_distinct = board
        .iter()
        .enumerate()
        .all(|(i, a)| board[i + 1..].iter().all(|b| a.rank() != b.rank()));
    ranks_distinct
        && ((a.rank() == highest && b.rank() <= 4) || (b.rank() == highest && a.rank() <= 4))
        && board
            .iter()
            .filter(|c| c.rank() == a.rank() || c.rank() == b.rank())
            .count()
            == 1
}

#[derive(Debug, Serialize)]
pub struct StrategyProbe {
    pub scenario: Scenario,
    pub query_index: usize,
    pub query: VisibleQuery,
    pub candidate: Lookup,
    pub incumbent: Lookup,
    pub total_variation: f64,
    pub candidate_support: Vec<usize>,
    pub incumbent_support: Vec<usize>,
}

#[derive(Debug, Serialize)]
pub struct CorpusReport {
    pub queries: usize,
    pub digest: String,
    pub coverage: CoverageReport,
    pub distinct_matched_keys: [BTreeSet<String>; 4],
}

#[derive(Debug, Serialize)]
pub struct ProbeReport {
    pub phase22: CorpusReport,
    pub diagnostic: CorpusReport,
    pub combined_matched: [MatchedStreet; 4],
    pub combined_matched_gate: bool,
    pub scenarios: Vec<StrategyProbe>,
    pub missing_scenarios: Vec<Scenario>,
}

fn corpus_report(
    candidate: &Blueprint,
    incumbent: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    queries: &[VisibleQuery],
) -> Result<CorpusReport, LookupError> {
    let serialized =
        serde_json::to_vec(queries).map_err(|_| LookupError::Invalid("corpus serialization"))?;
    let digest = blake3::hash(&serialized).to_hex().to_string();
    let mut accumulator = CoverageAccumulator::default();
    for query in queries {
        let (state, _, _) = query.replay(rules, 244)?;
        let left = candidate.lookup(query, rules, model)?;
        let right = incumbent.lookup(query, rules, model)?;
        accumulator.record(&CoverageObservation::new(query, &state, &left, &right, 0)?)?;
    }
    // Shared corpus observations use the arm-zero slot for the paired shadow
    // queries. Actual-play coverage is a separate measurement.
    let distinct_matched_keys = accumulator.keys.clone();
    let mut coverage = accumulator.finish();
    coverage.actual_by_arm_street =
        std::array::from_fn(|_| std::array::from_fn(|_| CoverageCounts::default().into()));
    for stratum in &mut coverage.strata {
        stratum.actual = CoverageCounts::default().into();
    }
    coverage.actual_gate = false;
    Ok(CorpusReport {
        queries: queries.len(),
        digest,
        coverage,
        distinct_matched_keys,
    })
}

pub fn run_probes(
    candidate: &Blueprint,
    incumbent: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    phase22: &[VisibleQuery],
) -> Result<ProbeReport, LookupError> {
    candidate.check_environment(rules, model)?;
    incumbent.check_environment(rules, model)?;
    if phase22.len() != 1303 {
        return Err(LookupError::Invalid("Phase 22 corpus query count"));
    }
    let diagnostic = diagnostic_corpus(rules)?;
    let mut indices = [None; Scenario::ALL.len()];
    for (index, query) in diagnostic.iter().enumerate() {
        let (state, _, _) = query.replay(rules, 244)?;
        for (scenario, selected) in Scenario::ALL.into_iter().zip(&mut indices) {
            if selected.is_none() && scenario.matches(query, &state)? {
                *selected = Some(index);
            }
        }
        if indices.iter().all(Option::is_some) {
            break;
        }
    }
    let mut scenarios = Vec::new();
    let mut missing_scenarios = Vec::new();
    for (scenario, index) in Scenario::ALL.into_iter().zip(indices) {
        let Some(index) = index else {
            missing_scenarios.push(scenario);
            continue;
        };
        let query = diagnostic[index].clone();
        let left = candidate.lookup(&query, rules, model)?;
        let right = incumbent.lookup(&query, rules, model)?;
        if left.key != right.key || left.actions != right.actions {
            return Err(LookupError::Incompatible("probe key or actions differ"));
        }
        let support = |lookup: &Lookup| {
            lookup
                .probabilities
                .iter()
                .enumerate()
                .filter_map(|(index, &p)| (p > 0.0).then_some(index))
                .collect()
        };
        scenarios.push(StrategyProbe {
            scenario,
            query_index: index,
            query,
            total_variation: total_variation(&left.probabilities, &right.probabilities),
            candidate_support: support(&left),
            incumbent_support: support(&right),
            candidate: left,
            incumbent: right,
        });
    }
    let phase22 = corpus_report(candidate, incumbent, rules, model, phase22)?;
    let diagnostic = corpus_report(candidate, incumbent, rules, model, &diagnostic)?;
    let combined_matched = std::array::from_fn(|street| {
        let distinct_keys = phase22.distinct_matched_keys[street]
            .union(&diagnostic.distinct_matched_keys[street])
            .count();
        let phase22_street = &phase22.coverage.matched[street];
        let diagnostic_street = &diagnostic.coverage.matched[street];
        let seats: Vec<_> = (0..6)
            .filter(|seat| {
                phase22_street.seats.contains(seat) || diagnostic_street.seats.contains(seat)
            })
            .collect();
        MatchedStreet {
            distinct_keys,
            attempts: phase22_street.attempts + diagnostic_street.attempts,
            meets_gate: distinct_keys >= 32 && seats.len() == 6,
            seats,
        }
    });
    let combined_matched_gate = combined_matched.iter().all(|street| street.meets_gate);
    Ok(ProbeReport {
        phase22,
        diagnostic,
        combined_matched,
        combined_matched_gate,
        scenarios,
        missing_scenarios,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FittingCell {
    pub hands: u64,
    pub chip_sum: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FittingTrial {
    pub hand_id: u64,
    pub seat: usize,
    pub rule: DiagnosticRule,
    pub net_chips: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttackerFit {
    pub hands: u64,
    pub deck_seed: u64,
    pub strategy_seed: u64,
    pub target_digest: String,
    pub background_digests: [String; 4],
    pub selected: [DiagnosticRule; 6],
    pub cells: [[FittingCell; 3]; 6],
    pub trials: Vec<FittingTrial>,
}

pub fn fit_attacker<'a>(
    arena: &crate::lineup::Arena<'a>,
    target: crate::lineup::Agent<'a>,
    backgrounds: [crate::lineup::Agent<'a>; 4],
) -> Result<AttackerFit, crate::lineup::ArenaError> {
    use crate::lineup::{Agent, ArenaError};
    if arena.deck_seed() != ATTACKER_FIT_SEED || arena.strategy_seed() != ATTACKER_FIT_SEED {
        return Err(ArenaError::Invalid("attacker fitting seeds"));
    }
    let Agent::Blueprint(target_blueprint) = target else {
        return Err(ArenaError::Invalid(
            "attacker fitting target must be archived R1",
        ));
    };
    let metadata = target_blueprint.metadata();
    if metadata.variant != "R1"
        || metadata.source.identity.seed != 17
        || metadata.source.source_boundary != 100_032
        || metadata.buckets != [12; 3]
        || metadata.encoding != crate::Encoding::F32
        || metadata.source.averaging.is_some()
    {
        return Err(ArenaError::Invalid("attacker fitting target identity"));
    }
    let mut background_digests = std::array::from_fn(|_| String::new());
    for (index, agent) in backgrounds.iter().enumerate() {
        let Agent::Blueprint(blueprint) = agent else {
            return Err(ArenaError::Invalid(
                "attacker fitting background must be archived",
            ));
        };
        background_digests[index] = blueprint.digest().to_owned();
    }
    const RULES: [DiagnosticRule; 3] = [
        DiagnosticRule::Passive,
        DiagnosticRule::Uniform,
        DiagnosticRule::Aggressive,
    ];
    let mut cells = [[FittingCell::default(); 3]; 6];
    let mut trials = Vec::with_capacity(ATTACKER_FIT_HANDS as usize);
    for hand_id in 0..ATTACKER_FIT_HANDS {
        // Every complete block visits each of eighteen cells exactly once.
        // Shift the cyclic order per block to spread the final remainder.
        let cell = ((hand_id % 18 + hand_id / 18) % 18) as usize;
        let seat = cell / 3;
        let rule = cell % 3;
        let mut agents = [target; 6];
        agents[seat] = Agent::Rule(RULES[rule]);
        for (i, background) in backgrounds.iter().copied().enumerate() {
            agents[(seat + i + 2) % 6] = background;
        }
        let hand = arena.play_hand(hand_id, seat as u8, 0, agents, false)?;
        let net_chips = hand.utilities[seat];
        cells[seat][rule].hands += 1;
        cells[seat][rule].chip_sum += net_chips;
        trials.push(FittingTrial {
            hand_id,
            seat,
            rule: RULES[rule],
            net_chips,
        });
    }
    let selected = std::array::from_fn(|seat| {
        let mut best = 0;
        for rule in 1..RULES.len() {
            let candidate = cells[seat][rule];
            let incumbent = cells[seat][best];
            // Compare means exactly; order above is the stable tie break.
            if i128::from(candidate.chip_sum) * i128::from(incumbent.hands)
                > i128::from(incumbent.chip_sum) * i128::from(candidate.hands)
            {
                best = rule;
            }
        }
        RULES[best]
    });
    Ok(AttackerFit {
        hands: ATTACKER_FIT_HANDS,
        deck_seed: arena.deck_seed(),
        strategy_seed: arena.strategy_seed(),
        target_digest: target_blueprint.digest().to_owned(),
        background_digests,
        selected,
        cells,
        trials,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rinnegan_store::policy::reference_rules;

    #[test]
    fn coverage_reconciliation() {
        let categories = [
            Category::Exact,
            Category::UnseenHistory,
            Category::UnseenBucket,
            Category::UndefinedAverage,
            Category::Forced,
            Category::OffTree,
            Category::Incompatible,
            Category::Invalid,
        ];
        let mut accumulator = CoverageAccumulator::default();
        for category in categories {
            accumulator
                .record(&CoverageObservation {
                    arm: 0,
                    seat: 0,
                    street: 0,
                    pot_category: PotCategory::Unopened,
                    stack_pot_ratio: StackPotRatio::TwelveOrMore,
                    categories: [category, Category::UnseenHistory],
                    matched_exact_key: None,
                })
                .unwrap();
        }
        let report = accumulator.finish();
        let focal = &report.actual_by_arm_street[0][0];
        assert_eq!(focal.counts.attempts, 8);
        assert!(focal.counts.reconciles());
        assert_eq!(focal.coverage, Some(1.0 / 3.0));
        assert_eq!(focal.fallback_exposure, Some(0.75));
        assert!(!report.actual_gate);
        assert!(!report.matched_gate);
        assert_eq!(report.shadow_by_arm_street[0][0][1].counts.attempts, 8);
        assert_eq!(report.actual_by_arm_street[1][0].coverage, None);
    }

    #[test]
    fn matched_keys_deduplicate_and_actual_gate_is_strict() {
        let mut accumulator = CoverageAccumulator::default();
        for arm in 0..2 {
            for street in 0..4 {
                for index in 0..32_u8 {
                    let observation = CoverageObservation {
                        arm,
                        seat: usize::from(index % 6),
                        street,
                        pot_category: PotCategory::Unopened,
                        stack_pot_ratio: StackPotRatio::TwelveOrMore,
                        categories: [Category::Exact; 2],
                        matched_exact_key: Some(blake3::hash(&[index]).to_hex().to_string()),
                    };
                    accumulator.record(&observation).unwrap();
                    accumulator.record(&observation).unwrap();
                }
            }
        }
        let report = accumulator.finish();
        assert!(report.matched_gate);
        assert!(report.actual_gate);
        assert_eq!(report.matched[0].distinct_keys, 32);
        assert_eq!(report.matched[0].attempts, 128);

        let counts = CoverageCounts {
            attempts: 2,
            exact: 1,
            undefined_average: 1,
            ..CoverageCounts::default()
        };
        assert_eq!(counts.coverage(), Some(1.0));
        assert_eq!(counts.fallback_exposure(), Some(0.5));
        assert!(!counts.actual_gate());
    }

    #[test]
    fn candidate_independent_probes_cover_frozen_scenarios() {
        let rules = reference_rules().unwrap();
        let corpus = diagnostic_corpus(&rules).unwrap();
        let mut present = [false; Scenario::ALL.len()];
        for query in &corpus {
            let (state, _, _) = query.replay(&rules, 244).unwrap();
            for (scenario, found) in Scenario::ALL.into_iter().zip(&mut present) {
                if !*found {
                    *found = scenario.matches(query, &state).unwrap();
                }
            }
            if present.iter().all(|&found| found) {
                break;
            }
        }
        let missing: Vec<_> = Scenario::ALL
            .into_iter()
            .zip(present)
            .filter_map(|(scenario, found)| (!found).then_some(scenario))
            .collect();
        assert!(missing.is_empty(), "missing legal probes: {missing:?}");
    }
}
