//! One frozen, deterministic external-sampling pass per commit.
#[cfg(feature = "worker-software-profile")]
use crate::software_profile::{self, Allocation, Timer};
use crate::{
    DecisionKey, PathEdge, Row, RunLimits, TrainError, adapter,
    map::{self, DeltaRow, MapUsage, street_index},
    pruning::{
        self, PassDecision, PruneMode, PruningConfig, PruningCounts, PruningExample,
        PruningPassCounts, PruningReason,
    },
    targeted::{self, PathState, Targeting, Telemetry, TraceExample},
};
use rinnegan_abstraction::{
    MAX_MENU_WIDTH, MenuId, artifact::VerifiedArtifact, cache::AssignmentCache,
};
use rinnegan_cards::{Deal, deal};
use rinnegan_cfr::{
    full::unit_regrets,
    sample::{DrawKind, DrawSource, SeededDraws},
};
use rinnegan_game::{
    Action, HandContext, Phase, PublicState, Seat, ValidatedRules, apply, reveal_next, settle,
};
use rinnegan_store::RegretView;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use rinnegan_store::policy::RunIdentity;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreetCounters {
    pub target_visits: u64,
    pub opponent_reads: u64,
    pub opponent_misses: u64,
    pub forced: u64,
    pub assignments: u64,
    pub action_slots: u64,
    pub new_rows: u64,
    #[serde(default, skip_serializing_if = "PruningCounts::is_zero")]
    pub pruning: PruningCounts,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCounters {
    pub streets: [StreetCounters; 4],
    pub terminals: u64,
    pub reveals: u64,
    pub showdowns: u64,
    #[serde(default, skip_serializing_if = "PruningPassCounts::is_zero")]
    pub pruning_passes: PruningPassCounts,
}

fn capacity_error(component: &'static str, required: usize, available: usize) -> TrainError {
    match (u64::try_from(required), u64::try_from(available)) {
        (Ok(required), Ok(available)) => TrainError::ResourceCapacity {
            component,
            required,
            available,
        },
        _ => TrainError::Numeric("resource capacity width"),
    }
}

fn add(target: &mut u64, value: u64) -> Result<(), TrainError> {
    *target = target
        .checked_add(value)
        .ok_or(TrainError::Numeric("counter overflow"))?;
    Ok(())
}
impl RunCounters {
    pub fn checked_add(mut self, other: Self) -> Result<Self, TrainError> {
        add(&mut self.terminals, other.terminals)?;
        add(&mut self.reveals, other.reveals)?;
        add(&mut self.showdowns, other.showdowns)?;
        self.pruning_passes.checked_add(other.pruning_passes)?;
        for (total, pass) in self.streets.iter_mut().zip(other.streets) {
            add(&mut total.target_visits, pass.target_visits)?;
            add(&mut total.opponent_reads, pass.opponent_reads)?;
            add(&mut total.opponent_misses, pass.opponent_misses)?;
            add(&mut total.forced, pass.forced)?;
            add(&mut total.assignments, pass.assignments)?;
            add(&mut total.action_slots, pass.action_slots)?;
            add(&mut total.new_rows, pass.new_rows)?;
            total.pruning.checked_add(pass.pruning)?;
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceEvent {
    Opponent {
        key: DecisionKey,
        visible_digest: String,
        actions: Vec<Action>,
        policy: Vec<f64>,
        selected: usize,
        unit53: Option<u64>,
    },
    Target {
        key: DecisionKey,
        visible_digest: String,
        actions: Vec<Action>,
        policy: Vec<f64>,
        action_values: Vec<f64>,
        utility: f64,
        delta: Vec<f64>,
        before: Vec<f64>,
        after: Vec<f64>,
    },
    PrunedTarget {
        key: DecisionKey,
        visible_digest: String,
        actions: Vec<Action>,
        policy: Vec<f64>,
        action_values: Vec<Option<f64>>,
        utility: f64,
        delta: Vec<Option<f64>>,
        before: Vec<f64>,
        after: Vec<f64>,
    },
    Forced {
        path: Vec<PathEdge>,
        actor: Seat,
        action: Action,
    },
    Reveal {
        path: Vec<PathEdge>,
    },
    Terminal {
        path: Vec<PathEdge>,
        utilities: [i64; 6],
    },
}

#[derive(Debug, Serialize)]
pub struct PassReport {
    pub pass: u64,
    pub target: Seat,
    pub utility: f64,
    pub counters: RunCounters,
    pub map: MapUsage,
    pub peak_scratch_bytes: usize,
    pub trace_digest: String,
    pub trace: Vec<TraceEvent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub targeted: Option<Telemetry>,
}

#[derive(Clone, Debug)]
pub struct SerialRun {
    pub identity: RunIdentity,
    pub limits: RunLimits,
    pub rows: BTreeMap<DecisionKey, Row>,
    pub next_pass: u64,
    pub seat_passes: [u64; 6],
    pub counters: RunCounters,
}

impl SerialRun {
    pub fn new(identity: RunIdentity, limits: RunLimits) -> Result<Self, TrainError> {
        let result = Self {
            identity,
            limits,
            rows: BTreeMap::new(),
            next_pass: 0,
            seat_passes: [0; 6],
            counters: RunCounters::default(),
        };
        result.validate_run()?;
        Ok(result)
    }

    pub fn validate_run(&self) -> Result<(), TrainError> {
        self.validate_boundary()?;
        let mut rows_by_street = [0u64; 4];
        let mut slots_by_street = [0u64; 4];
        for (key, row) in &self.rows {
            let street = street_index(key.street);
            add(&mut rows_by_street[street], 1)?;
            add(
                &mut slots_by_street[street],
                u64::try_from(row.actions.len()).map_err(|_| TrainError::Numeric("row slots"))?,
            )?;
        }
        self.validate_counters(rows_by_street, slots_by_street)?;
        map::usage(&self.rows, self.limits)?;
        Ok(())
    }

    /// Validate shared run metadata independently of the row representation.
    pub(crate) fn validate_boundary(&self) -> Result<(), TrainError> {
        self.limits.validate()?;
        if self.identity.stop_after_passes == 0
            || self.next_pass > self.identity.stop_after_passes
            || self.identity.menu != *MenuId::SmallV1.digest().as_bytes()
            || self.identity.rules != *adapter::reference_rules()?.fingerprint().as_bytes()
        {
            return Err(TrainError::Invalid("run identity or schedule"));
        }
        for (index, count) in self.seat_passes.iter().enumerate() {
            if *count != self.next_pass / 6 + u64::from((index as u64) < self.next_pass % 6) {
                return Err(TrainError::Invalid("seat pass counters"));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_counters(
        &self,
        rows_by_street: [u64; 4],
        slots_by_street: [u64; 4],
    ) -> Result<(), TrainError> {
        // Each traversal node is one decision, terminal, reveal or showdown.
        // Wide u128 intermediates cover any combination of persisted u64 counts
        // without narrowing, including the product of pass and node limits.
        let mut nodes = u128::from(self.counters.terminals)
            + u128::from(self.counters.reveals)
            + u128::from(self.counters.showdowns);
        let mut leaves = u128::from(self.next_pass);
        self.counters.pruning_passes.validate(self.seat_passes)?;
        let pruning = !self.counters.pruning_passes.is_zero();
        for ((counter, rows), stored_slots) in self
            .counters
            .streets
            .iter()
            .zip(rows_by_street)
            .zip(slots_by_street)
        {
            let visits = u128::from(counter.target_visits);
            let slots = u128::from(counter.action_slots);
            if slots < visits * 2
                || slots > visits * MAX_MENU_WIDTH as u128
                || counter.action_slots < stored_slots
                || counter.new_rows != rows
                || counter.new_rows > counter.target_visits
                || counter.opponent_misses > counter.opponent_reads
                || counter.assignments
                    != counter
                        .target_visits
                        .checked_add(counter.opponent_reads)
                        .ok_or(TrainError::Numeric("assignments"))?
            {
                return Err(TrainError::Invalid("inconsistent decision counters"));
            }
            counter
                .pruning
                .validate(counter.action_slots, counter.target_visits, pruning)?;
            let evaluated = if pruning {
                u128::from(counter.pruning.evaluated)
            } else {
                slots
            };
            nodes = nodes
                .checked_add(
                    visits + u128::from(counter.opponent_reads) + u128::from(counter.forced),
                )
                .ok_or(TrainError::Numeric("visit total"))?;
            // External-sampling opponent, forced and chance nodes each have
            // exactly one child; only target menus add multiple leaves.
            leaves = leaves
                .checked_add(evaluated - visits)
                .ok_or(TrainError::Numeric("terminal total"))?;
        }
        let max_nodes = u128::from(self.next_pass)
            .checked_mul(u128::from(self.limits.max_nodes))
            .ok_or(TrainError::Numeric("total node limit"))?;
        if nodes > max_nodes {
            return Err(TrainError::Invalid("inconsistent traversal node counters"));
        }
        if u128::from(self.counters.terminals) != leaves
            || u128::from(self.counters.reveals) > u128::from(self.counters.terminals) * 3
            || self.counters.terminals < self.next_pass
            || self.counters.showdowns > self.counters.terminals
            || (self.next_pass == 0 && self.counters != RunCounters::default())
        {
            return Err(TrainError::Invalid("inconsistent terminal counters"));
        }
        Ok(())
    }

    /// Independent full-path frozen oracle for the 96-pass learning schedule.
    /// Each visit is retained in absolute pass order, then adjacent pairs are
    /// combined in successive rounds without using resident prefix or index code.
    pub fn run_frozen_epoch_reference(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
    ) -> Result<Vec<String>, TrainError> {
        self.run_frozen_epoch_reference_with_schedule(
            rules,
            model,
            cache,
            crate::epoch::EPOCH_PASSES,
        )
    }

    pub fn run_frozen_epoch_reference_with_schedule(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
        epoch_passes: u64,
    ) -> Result<Vec<String>, TrainError> {
        crate::epoch::contract(epoch_passes)?;
        self.validate_run()?;
        let next = self
            .next_pass
            .checked_add(epoch_passes)
            .ok_or(TrainError::Numeric("oracle pass boundary"))?;
        if !self.next_pass.is_multiple_of(epoch_passes) || next > self.identity.stop_after_passes {
            return Err(TrainError::Invalid("oracle epoch boundary"));
        }
        let mut pending = BTreeMap::<DecisionKey, (Vec<Action>, Vec<Vec<f64>>)>::new();
        let mut counters = RunCounters::default();
        let mut trace_digests = Vec::new();
        let mut retained = 0usize;
        for pass in self.next_pass..next {
            let draft = walk_pass(
                &self.rows,
                self.identity,
                self.limits,
                pass,
                rules,
                model,
                cache,
                false,
                [4; 3],
                None,
            )?;
            counters = counters.checked_add(draft.counters)?;
            trace_digests.push(draft.trace_digest);
            for delta in draft.updates {
                retained = retained
                    .checked_add(
                        512 + delta.key.path.len() * size_of::<PathEdge>()
                            + delta.actions.len() * size_of::<Action>()
                            + delta.deltas.len() * size_of::<f64>(),
                    )
                    .ok_or(TrainError::Limit("oracle retained bytes"))?;
                if retained > self.limits.map_bytes {
                    return Err(TrainError::Limit("oracle retained bytes"));
                }
                let group = pending
                    .entry(delta.key)
                    .or_insert_with(|| (delta.actions.clone(), Vec::new()));
                if group.0 != delta.actions {
                    return Err(TrainError::Invalid("oracle action layout"));
                }
                group.1.push(delta.deltas);
            }
        }
        let mut rows = self.rows.clone();
        for (key, (actions, mut visits)) in pending {
            while visits.len() > 1 {
                let mut next_level = Vec::with_capacity(visits.len().div_ceil(2));
                let mut remaining = visits.into_iter();
                while let Some(mut left) = remaining.next() {
                    if let Some(right) = remaining.next() {
                        for (a, b) in left.iter_mut().zip(right) {
                            *a += b;
                            if !a.is_finite() {
                                return Err(TrainError::Numeric("oracle reduced regret"));
                            }
                        }
                    }
                    next_level.push(left);
                }
                visits = next_level;
            }
            let width = actions.len();
            let row = rows.entry(key.clone()).or_insert_with(|| {
                counters.streets[street_index(key.street)].new_rows += 1;
                Row {
                    actions: actions.clone(),
                    regrets: vec![0.0; width],
                }
            });
            if row.actions != actions {
                return Err(TrainError::Invalid("oracle prior layout"));
            }
            for (regret, delta) in row
                .regrets
                .iter_mut()
                .zip(visits.pop().expect("nonempty visit group"))
            {
                let cumulative = delta + *regret;
                *regret = cumulative;
                if !regret.is_finite() {
                    return Err(TrainError::Numeric("oracle cumulative regret"));
                }
            }
        }
        let mut seat_passes = self.seat_passes;
        for count in &mut seat_passes {
            add(count, epoch_passes / 6)?;
        }
        let candidate = Self {
            identity: self.identity,
            limits: self.limits,
            rows,
            next_pass: next,
            seat_passes,
            counters: self.counters.checked_add(counters)?,
        };
        candidate.validate_run()?;
        *self = candidate;
        Ok(trace_digests)
    }

    pub fn next_deal(&self) -> Deal {
        deal(self.identity.seed, self.next_pass)
    }

    pub fn run_pass(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
        trace: bool,
    ) -> Result<PassReport, TrainError> {
        self.run_pass_inner(rules, model, cache, trace, None)
    }

    pub fn run_targeted_pass(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
        trace: bool,
        targeting: &Targeting,
    ) -> Result<PassReport, TrainError> {
        targeting.trie.validate_rules(rules)?;
        self.run_pass_inner(rules, model, cache, trace, Some(targeting))
    }

    fn run_pass_inner(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
        trace: bool,
        targeting: Option<&Targeting>,
    ) -> Result<PassReport, TrainError> {
        self.validate_run()?;
        let mut draft = walk_pass_with_pruning(
            &self.rows,
            self.identity,
            self.limits,
            self.next_pass,
            rules,
            model,
            cache,
            trace,
            [4; 3],
            None,
            None,
            false,
            targeting,
        )?;
        let pass = self.next_pass;
        let target = Seat::ORDER[(pass % 6) as usize];
        let map::Prepared {
            rows: prepared,
            usage: map,
            new_rows,
            peak_scratch: peak_scratch_bytes,
        } = map::prepare(&self.rows, &draft.updates, self.limits, draft.scratch_used)?;
        for (counter, rows) in draft.counters.streets.iter_mut().zip(new_rows) {
            counter.new_rows = rows;
        }
        let counters = self.counters.checked_add(draft.counters)?;
        let next_pass = pass
            .checked_add(1)
            .ok_or(TrainError::Numeric("pass overflow"))?;
        let mut seat_passes = self.seat_passes;
        add(&mut seat_passes[target.index()], 1)?;
        let report = PassReport {
            pass,
            target,
            utility: draft.utility,
            counters: draft.counters,
            map,
            peak_scratch_bytes,
            trace_digest: draft.trace_digest,
            trace: draft.trace,
            targeted: draft.targeted,
        };
        // All semantic errors, bounded resource checks and counter validation
        // precede mutation. BTreeMap insertion is bounded by the validated
        // conservative node charge. Rust does not expose fallible node insertion.
        for (key, row) in prepared {
            self.rows.insert(key, row);
        }
        self.counters = counters;
        self.next_pass = next_pass;
        self.seat_passes = seat_passes;
        Ok(report)
    }
}

pub(crate) fn regret_policy(regrets: RegretView<'_>) -> Result<Vec<f64>, rinnegan_cfr::CfrError> {
    match regrets {
        RegretView::F64(values) => rinnegan_cfr::full::regret_matching(values),
        RegretView::DiscountedF64 {
            values,
            last_epoch,
            epoch,
        } => {
            if values.len() > MAX_MENU_WIDTH || last_epoch == 0 || last_epoch > epoch {
                return Err(rinnegan_cfr::CfrError::Invalid(
                    "invalid discounted regret view",
                ));
            }
            let scale = f64::from(last_epoch) / f64::from(epoch);
            let mut scaled = [0.0; MAX_MENU_WIDTH];
            for (dest, value) in scaled.iter_mut().zip(values) {
                *dest = scale * value;
            }
            rinnegan_cfr::full::regret_matching(&scaled[..values.len()])
        }
        RegretView::F32(values) => rinnegan_cfr::full::f32_regret_matching(values),
        RegretView::I32 { units, .. } => rinnegan_cfr::full::integer_regret_matching(units),
    }
}

/// Narrow frozen policy boundary: return a borrowed exact regret row after
/// checking the regenerated ordered actions. A miss does not allocate storage.
pub(crate) trait FrozenRows {
    fn regrets(
        &self,
        key: &DecisionKey,
        actions: &[Action],
    ) -> Result<Option<RegretView<'_>>, TrainError>;
}

impl FrozenRows for BTreeMap<DecisionKey, Row> {
    fn regrets(
        &self,
        key: &DecisionKey,
        actions: &[Action],
    ) -> Result<Option<RegretView<'_>>, TrainError> {
        match self.get(key) {
            Some(row) if row.actions == actions => Ok(Some(RegretView::F64(&row.regrets))),
            Some(_) => Err(TrainError::Invalid("action ordering mismatch")),
            None => Ok(None),
        }
    }
}

/// One actual opponent draw from training, before applying the chosen action.
#[derive(Debug, Serialize)]
pub struct ChoiceTrace {
    pub pass: u64,
    pub event: u64,
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub policy_bits: [u64; MAX_MENU_WIDTH],
    pub selected: usize,
    pub unit53: Option<u64>,
}

pub(crate) struct ChoiceTraceBuffer {
    pub records: Vec<ChoiceTrace>,
    heap_bytes: usize,
    limit: usize,
}

impl ChoiceTraceBuffer {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            records: Vec::new(),
            heap_bytes: 0,
            limit,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        size_of::<Self>() + self.heap_bytes + self.records.capacity() * size_of::<ChoiceTrace>()
    }

    pub(crate) fn set_limit(&mut self, limit: usize) -> Result<(), TrainError> {
        self.limit = limit;
        if self.bytes() > limit {
            return Err(capacity_error("choice trace", self.bytes(), limit));
        }
        Ok(())
    }

    fn push(&mut self, record: ChoiceTrace) -> Result<(), TrainError> {
        let heap = record
            .key
            .path
            .capacity()
            .checked_mul(size_of::<PathEdge>())
            .and_then(|n| {
                n.checked_add(record.actions.capacity().checked_mul(size_of::<Action>())?)
            })
            .ok_or(TrainError::Limit("choice trace accounting"))?;
        let required = self
            .bytes()
            .checked_add(heap)
            .and_then(|n| {
                if self.records.len() == self.records.capacity() {
                    n.checked_add(size_of::<ChoiceTrace>())
                } else {
                    Some(n)
                }
            })
            .ok_or(TrainError::Limit("choice trace accounting"))?;
        if required > self.limit {
            return Err(capacity_error("choice trace", required, self.limit));
        }
        self.records
            .try_reserve_exact(1)
            .map_err(|_| TrainError::Limit("choice trace allocation"))?;
        self.heap_bytes = self
            .heap_bytes
            .checked_add(heap)
            .ok_or(TrainError::Limit("choice trace accounting"))?;
        if self.bytes() > self.limit {
            return Err(capacity_error("choice trace", self.bytes(), self.limit));
        }
        self.records.push(record);
        Ok(())
    }
}

pub(crate) struct PassDraft {
    pub utility: f64,
    pub counters: RunCounters,
    pub updates: Vec<DeltaRow>,
    pub masks: Vec<u8>,
    pub pruning_examples: Vec<PruningExample>,
    pub pruning_full_coverage: Option<pruning::FullTraceCoverage>,
    pub scratch_used: usize,
    pub trace_digest: String,
    pub trace: Vec<TraceEvent>,
    pub assignment_micros: u64,
    pub lookup_micros: u64,
    pub targeted: Option<Telemetry>,
}

#[allow(clippy::too_many_arguments)] // Shared logical inputs are independent of storage.
pub(crate) fn walk_pass(
    rows: &dyn FrozenRows,
    identity: RunIdentity,
    limits: RunLimits,
    pass: u64,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    cache: &mut AssignmentCache,
    trace: bool,
    buckets: [u16; 3],
    choice_trace: Option<&mut ChoiceTraceBuffer>,
) -> Result<PassDraft, TrainError> {
    walk_pass_with_pruning(
        rows,
        identity,
        limits,
        pass,
        rules,
        model,
        cache,
        trace,
        buckets,
        choice_trace,
        None,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn walk_pass_with_pruning(
    rows: &dyn FrozenRows,
    identity: RunIdentity,
    limits: RunLimits,
    pass: u64,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    cache: &mut AssignmentCache,
    trace: bool,
    buckets: [u16; 3],
    choice_trace: Option<&mut ChoiceTraceBuffer>,
    pruning: Option<(PruningConfig, PassDecision)>,
    collect_examples: bool,
    targeting: Option<&Targeting>,
) -> Result<PassDraft, TrainError> {
    if targeting.is_some() && pruning.is_some() {
        return Err(TrainError::Invalid("targeting requires unpruned R1"));
    }
    if pass >= identity.stop_after_passes {
        return Err(TrainError::Invalid("pass exceeds stop boundary"));
    }
    if identity.rules != *rules.fingerprint().as_bytes()
        || identity.artifact != model.identity()
        || adapter::model_buckets(model)? != buckets
        || cache.stats().bytes > limits.cache_bytes
    {
        return Err(TrainError::Invalid("incompatible trainer input"));
    }
    let target = Seat::ORDER[(pass % 6) as usize];
    let context = HandContext::new(format!("micro-pass-{pass}"), deal(identity.seed, pass))?;
    let root = PublicState::with_context(rules, &context)?;
    cache.clear_deal();
    if let Some(targeting) = targeting {
        let requested = Telemetry::reserved_bytes(&targeting.trie);
        if requested > limits.scratch_bytes {
            return Err(capacity_error(
                "targeted telemetry",
                requested,
                limits.scratch_bytes,
            ));
        }
    }
    let mut walk = Walk {
        rows,
        context: &context,
        model,
        cache,
        target,
        draws: SeededDraws::new(identity.seed, pass),
        limits,
        counters: RunCounters::default(),
        nodes: 0,
        scratch_used: 0,
        updates: Vec::new(),
        masks: Vec::new(),
        pruning,
        collect_examples,
        pruning_examples: Vec::new(),
        trace: Vec::new(),
        retain_trace: trace,
        choice_trace,
        pass,
        choice_event: 0,
        trace_hash: blake3::Hasher::new(),
        assignment_nanos: 0,
        lookup_nanos: 0,
        targeting,
        targeted: targeting.map(|t| Telemetry::new(&t.trie)).transpose()?,
    };
    if let Some(telemetry) = &walk.targeted {
        walk.charge(telemetry.bytes())?;
    }
    // Same bounded recursion and state/path accounting for both backends.
    walk.charge(
        limits
            .max_path
            .checked_mul(4096 + limits.max_path * 64)
            .ok_or(TrainError::Numeric("scratch depth"))?,
    )?;
    let mut path = Vec::new();
    path.try_reserve_exact(limits.max_path)
        .map_err(|_| TrainError::Limit("path allocation"))?;
    #[cfg(feature = "worker-software-profile")]
    software_profile::growth::<PathEdge>(Allocation::Path, limits.max_path, 0, path.capacity());
    if let Some((_, decision)) = pruning {
        walk.counters.pruning_passes.record(pass, decision)?;
    }
    let root_position = PathState::root(targeting.is_some());
    if let Some(telemetry) = &mut walk.targeted {
        telemetry.reach(root_position, target.index())?;
    }
    let utility = walk.visit(root, &mut path, root_position)?;
    let pruning_full_coverage = if collect_examples
        && pruning.is_some_and(|(_, decision)| decision.mode != PruneMode::Selective)
    {
        let evaluated = walk.counters.streets.iter().try_fold(0u64, |sum, street| {
            sum.checked_add(street.pruning.full_evaluated)
                .ok_or(TrainError::Numeric("full trace action count"))
        })?;
        Some(pruning::FullTraceCoverage {
            pass,
            evaluated,
            recorded: walk.pruning_examples.len() as u64,
        })
    } else {
        None
    };
    Ok(PassDraft {
        utility,
        counters: walk.counters,
        updates: walk.updates,
        masks: walk.masks,
        pruning_examples: walk.pruning_examples,
        pruning_full_coverage,
        scratch_used: walk.scratch_used,
        trace_digest: walk.trace_hash.finalize().to_hex().to_string(),
        trace: walk.trace,
        assignment_micros: walk.assignment_nanos / 1_000,
        lookup_micros: walk.lookup_nanos / 1_000,
        targeted: walk.targeted,
    })
}

struct Walk<'a> {
    rows: &'a dyn FrozenRows,
    context: &'a HandContext,
    model: &'a VerifiedArtifact,
    cache: &'a mut AssignmentCache,
    target: Seat,
    draws: SeededDraws,
    limits: RunLimits,
    counters: RunCounters,
    nodes: u64,
    scratch_used: usize,
    updates: Vec<DeltaRow>,
    masks: Vec<u8>,
    pruning: Option<(PruningConfig, PassDecision)>,
    collect_examples: bool,
    pruning_examples: Vec<PruningExample>,
    trace: Vec<TraceEvent>,
    retain_trace: bool,
    choice_trace: Option<&'a mut ChoiceTraceBuffer>,
    pass: u64,
    choice_event: u64,
    trace_hash: blake3::Hasher,
    assignment_nanos: u64,
    lookup_nanos: u64,
    targeting: Option<&'a Targeting>,
    targeted: Option<Telemetry>,
}

impl Walk<'_> {
    fn charge(&mut self, bytes: usize) -> Result<(), TrainError> {
        self.scratch_used = self
            .scratch_used
            .checked_add(bytes)
            .ok_or(TrainError::Numeric("scratch bytes"))?;
        if self.scratch_used > self.limits.scratch_bytes {
            return Err(capacity_error(
                "scratch bytes",
                self.scratch_used,
                self.limits.scratch_bytes,
            ));
        }
        Ok(())
    }
    fn event(&mut self, event: TraceEvent) -> Result<(), TrainError> {
        let bytes = serde_json::to_vec(&event)?;
        self.trace_hash.update(&(bytes.len() as u64).to_le_bytes());
        self.trace_hash.update(&bytes);
        if self.retain_trace {
            self.charge(
                bytes
                    .len()
                    .checked_mul(2)
                    .and_then(|n| n.checked_add(256))
                    .ok_or(TrainError::Numeric("trace bytes"))?,
            )?;
            self.trace
                .try_reserve(1)
                .map_err(|_| TrainError::Limit("trace allocation"))?;
            self.trace.push(event);
        } else if let Some(trace) = self.choice_trace.as_mut()
            && let TraceEvent::Opponent {
                key,
                actions,
                policy,
                selected,
                unit53,
                ..
            } = event
        {
            let mut policy_bits = [0; MAX_MENU_WIDTH];
            for (bits, probability) in policy_bits.iter_mut().zip(policy) {
                *bits = probability.to_bits();
            }
            trace.push(ChoiceTrace {
                pass: self.pass,
                event: self.choice_event,
                key,
                actions,
                policy_bits,
                selected,
                unit53,
            })?;
            self.choice_event = self
                .choice_event
                .checked_add(1)
                .ok_or(TrainError::Numeric("choice event ordinal"))?;
        }
        Ok(())
    }
    fn descend(
        &mut self,
        state: PublicState,
        path: &mut Vec<PathEdge>,
        edge: PathEdge,
        position: PathState,
        sampled: bool,
    ) -> Result<f64, TrainError> {
        if path.len() == self.limits.max_path {
            let required = path
                .len()
                .checked_add(1)
                .ok_or(TrainError::Numeric("path depth"))?;
            return Err(capacity_error("path depth", required, self.limits.max_path));
        }
        path.push(edge);
        let next = position.advance(self.targeting.map(|t| &t.trie), edge);
        if let Some(telemetry) = &mut self.targeted {
            telemetry.edge(next, self.target.index(), sampled)?;
        }
        let result = self.visit(state, path, next);
        path.pop();
        result
    }
    #[allow(clippy::too_many_arguments)] // A decision's frozen policy, legal menu and state are separate inputs.
    fn pruning_mask(
        &mut self,
        config: PruningConfig,
        decision: PassDecision,
        state: &PublicState,
        key: &DecisionKey,
        actions: &[Action],
        policy: &[f64],
        regrets: Option<&[f64]>,
    ) -> Result<u8, TrainError> {
        let street = street_index(key.street);
        let full = pruning::full_mask(actions.len());
        if decision.mode != PruneMode::Selective {
            let counts = &mut self.counters.streets[street].pruning;
            add(&mut counts.evaluated, actions.len() as u64)?;
            add(&mut counts.full_evaluated, actions.len() as u64)?;
            if self.collect_examples {
                for (index, action) in actions.iter().copied().enumerate() {
                    if self.pruning_examples.len() >= pruning::FULL_TRACE_ACTION_LIMIT {
                        break;
                    }
                    self.record_pruning_example(
                        key,
                        action,
                        policy[index],
                        regrets.map_or(0.0, |row| row[index]),
                        config.threshold(),
                        PruningReason::FullPass,
                        false,
                    )?;
                }
            }
            return Ok(full);
        }
        let uniform = policy.iter().all(|p| *p == policy[0]);
        let threshold = config.threshold();
        let mut reasons = [PruningReason::Uncertain; MAX_MENU_WIDTH];
        let mut mask = full;
        for (index, action) in actions.iter().copied().enumerate() {
            let regret = regrets.map_or(0.0, |row| row[index]);
            let mut reason = pruning::classify(
                key.street,
                regrets.is_some(),
                uniform,
                policy[index],
                regret,
                threshold,
            );
            if reason == PruningReason::Eligible {
                let successor = apply(state, key.actor, action)?;
                reason = pruning::inspect_successor(&successor);
            }
            if reason == PruningReason::Eligible {
                mask &= !(1u8 << index);
            }
            reasons[index] = reason;
        }
        // A valid policy always has positive mass. Retain the full legal menu
        // defensively if a future eligibility rule ever empties the kept set.
        if mask == 0 {
            mask = full;
        }
        for (index, action) in actions.iter().copied().enumerate() {
            let skipped = mask & (1u8 << index) == 0;
            let reason = reasons[index];
            self.counters.streets[street]
                .pruning
                .count(reason, skipped)?;
            if self.collect_examples
                && self
                    .pruning_examples
                    .iter()
                    .filter(|sample| sample.skipped == skipped)
                    .count()
                    < 2
            {
                self.record_pruning_example(
                    key,
                    action,
                    policy[index],
                    regrets.map_or(0.0, |row| row[index]),
                    threshold,
                    reason,
                    skipped,
                )?;
            }
        }
        Ok(mask)
    }

    #[allow(clippy::too_many_arguments)] // Explicit fields avoid allocating a cloned key before scratch admission.
    fn record_pruning_example(
        &mut self,
        key: &DecisionKey,
        action: Action,
        probability: f64,
        regret: f64,
        threshold: f64,
        reason: PruningReason,
        skipped: bool,
    ) -> Result<(), TrainError> {
        self.charge(
            size_of::<PruningExample>()
                .checked_mul(2)
                .and_then(|bytes| {
                    bytes.checked_add(key.path.len().checked_mul(size_of::<PathEdge>())?)
                })
                .ok_or(TrainError::Limit("pruning example charge"))?,
        )?;
        self.pruning_examples
            .try_reserve_exact(1)
            .map_err(|_| TrainError::Limit("pruning examples"))?;
        self.pruning_examples.push(PruningExample {
            pass: self.pass,
            key: key.clone(),
            action,
            probability,
            regret,
            threshold,
            reason,
            skipped,
        });
        Ok(())
    }

    fn visit(
        &mut self,
        state: PublicState,
        path: &mut Vec<PathEdge>,
        position: PathState,
    ) -> Result<f64, TrainError> {
        add(&mut self.nodes, 1)?;
        if self.nodes > self.limits.max_nodes {
            return Err(TrainError::ResourceCapacity {
                component: "node count",
                required: self.nodes,
                available: self.limits.max_nodes,
            });
        }
        let street = street_index(state.snapshot().street);
        match &state.snapshot().phase {
            Phase::Terminal { settlement } => {
                #[cfg(feature = "worker-software-profile")]
                let terminal_started = software_profile::start();
                if settlement
                    .utilities
                    .iter()
                    .map(|&v| i128::from(v))
                    .sum::<i128>()
                    != 0
                    || settlement
                        .final_stacks
                        .iter()
                        .map(|v| u128::from(v.get()))
                        .sum::<u128>()
                        != 60_000
                {
                    return Err(TrainError::Numeric("terminal conservation"));
                }
                add(&mut self.counters.terminals, 1)?;
                self.event(TraceEvent::Terminal {
                    path: path.clone(),
                    utilities: settlement.utilities,
                })?;
                let utility = settlement.utilities[self.target.index()] as f64;
                #[cfg(feature = "worker-software-profile")]
                software_profile::finish(terminal_started, Timer::Terminal, 0);
                Ok(utility)
            }
            Phase::Chance { next_street } => {
                add(&mut self.counters.reveals, 1)?;
                self.event(TraceEvent::Reveal { path: path.clone() })?;
                self.descend(
                    reveal_next(&state, self.context)?,
                    path,
                    PathEdge::Street(*next_street),
                    position,
                    false,
                )
            }
            Phase::Showdown => {
                add(&mut self.counters.showdowns, 1)?;
                #[cfg(feature = "worker-software-profile")]
                let settlement_started = software_profile::start();
                let settled = settle(&state, self.context)?;
                #[cfg(feature = "worker-software-profile")]
                software_profile::finish(settlement_started, Timer::Settlement, 0);
                self.visit(settled, path, position)
            }
            Phase::Betting { actor } => {
                let actor = *actor;
                let menu = MenuId::SmallV1.generate(&state, actor)?;
                let actions = menu.actions();
                if menu.is_forced() {
                    if let Some(telemetry) = &mut self.targeted {
                        telemetry.forced(position, self.target.index())?;
                    }
                    add(&mut self.counters.streets[street].forced, 1)?;
                    self.event(TraceEvent::Forced {
                        path: path.clone(),
                        actor,
                        action: actions[0],
                    })?;
                    return self.descend(
                        apply(&state, actor, actions[0])?,
                        path,
                        PathEdge::ActionOrdinal(0),
                        position,
                        false,
                    );
                }
                let input = adapter::observation(&state, self.context, actor)?;
                let assignment_started = std::time::Instant::now();
                let bucket = adapter::bucket(self.model, self.cache, &input)?;
                self.assignment_nanos = self.assignment_nanos.saturating_add(
                    u64::try_from(assignment_started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                );
                let key = DecisionKey {
                    path: path.clone(),
                    street: input.street(),
                    actor,
                    bucket,
                };
                let mut visible = blake3::Hasher::new();
                visible.update(input.canonical().as_bytes());
                visible.update(&serde_json::to_vec(&key)?);
                let visible_digest = visible.finalize().to_hex().to_string();
                let lookup_started = std::time::Instant::now();
                let frozen = self.rows.regrets(&key, actions)?;
                self.lookup_nanos = self.lookup_nanos.saturating_add(
                    u64::try_from(lookup_started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                );
                let miss = frozen.is_none();
                let policy = if let Some(regrets) = frozen {
                    regret_policy(regrets)?
                } else {
                    vec![1.0 / actions.len() as f64; actions.len()]
                };
                add(&mut self.counters.streets[street].assignments, 1)?;
                if actor != self.target {
                    add(&mut self.counters.streets[street].opponent_reads, 1)?;
                    add(
                        &mut self.counters.streets[street].opponent_misses,
                        u64::from(miss),
                    )?;
                    let selected = self.targeting.map_or(0, |t| t.choices(position));
                    let mut proposal = None;
                    let mut baseline_trace = None;
                    if let Some(telemetry) = &mut self.targeted {
                        let zero = if selected == 0 {
                            0
                        } else {
                            let baseline = targeted::baseline_tickets(&policy)?;
                            if (0..actions.len())
                                .any(|i| selected & (1 << i) != 0 && baseline[i] != 0)
                            {
                                baseline_trace = Some(baseline);
                            }
                            (0..actions.len())
                                .filter(|&i| selected & (1 << i) != 0 && baseline[i] == 0)
                                .count() as u64
                        };
                        telemetry.opponent(position, self.target.index(), zero)?;
                        if self.targeting.is_some_and(|t| t.treatment)
                            && position.corrections < targeted::DEPTH_CAP
                            && selected != 0
                        {
                            proposal = targeted::proposal(&policy, selected)?;
                        }
                    }
                    if let Some(proposal) = proposal {
                        let probabilities: [f64; MAX_MENU_WIDTH] =
                            std::array::from_fn(|i| proposal.probability(i));
                        let choice = self
                            .draws
                            .draw(DrawKind::Opponent, &probabilities[..actions.len()])?;
                        let ratio = proposal.ratio(choice.index)?;
                        let corrected = position.corrected(ratio)?;
                        if let Some(telemetry) = &mut self.targeted {
                            telemetry.example(TraceExample {
                                pass: self.pass,
                                node: position.node.ok_or(TrainError::Invalid(
                                    "targeted proposal without trie node",
                                ))?,
                                unit53: choice
                                    .unit53
                                    .ok_or(TrainError::Invalid("targeted draw grid"))?,
                                action: choice.index,
                                depth: corrected.corrections,
                                weight: corrected.weight,
                                baseline: proposal.baseline,
                                proposal: proposal.tickets,
                                factor: ratio,
                            });
                        }
                        self.event(TraceEvent::Opponent {
                            key,
                            visible_digest,
                            actions: actions.to_vec(),
                            policy: probabilities[..actions.len()].to_vec(),
                            selected: choice.index,
                            unit53: choice.unit53,
                        })?;
                        let value = self.descend(
                            apply(&state, actor, actions[choice.index])?,
                            path,
                            PathEdge::ActionOrdinal(choice.index as u8),
                            corrected,
                            true,
                        )?;
                        let value = ratio * value;
                        if !value.is_finite() {
                            return Err(TrainError::Numeric("targeted downstream utility"));
                        }
                        return Ok(value);
                    }
                    let choice = self.draws.draw(DrawKind::Opponent, &policy)?;
                    if let (Some(baseline), Some(telemetry)) = (baseline_trace, &mut self.targeted)
                    {
                        telemetry.example(TraceExample {
                            pass: self.pass,
                            node: position
                                .node
                                .ok_or(TrainError::Invalid("targeted trace without trie node"))?,
                            unit53: choice
                                .unit53
                                .ok_or(TrainError::Invalid("targeted draw grid"))?,
                            action: choice.index,
                            depth: position.corrections,
                            weight: position.weight,
                            baseline,
                            proposal: baseline,
                            factor: 1.0,
                        });
                    }
                    self.event(TraceEvent::Opponent {
                        key,
                        visible_digest,
                        actions: actions.to_vec(),
                        policy,
                        selected: choice.index,
                        unit53: choice.unit53,
                    })?;
                    return self.descend(
                        apply(&state, actor, actions[choice.index])?,
                        path,
                        PathEdge::ActionOrdinal(choice.index as u8),
                        position,
                        true,
                    );
                }
                add(&mut self.counters.streets[street].target_visits, 1)?;
                add(
                    &mut self.counters.streets[street].action_slots,
                    actions.len() as u64,
                )?;
                let full_mask = pruning::full_mask(actions.len());
                let mask = if let Some((config, decision)) = self.pruning {
                    let regrets = match frozen {
                        Some(RegretView::F64(values)) => Some(values),
                        None => None,
                        Some(_) => {
                            return Err(TrainError::Invalid("pruning requires unweighted f64"));
                        }
                    };
                    self.pruning_mask(config, decision, &state, &key, actions, &policy, regrets)?
                } else {
                    full_mask
                };
                let mut q = Vec::with_capacity(actions.len());
                #[cfg(feature = "worker-software-profile")]
                software_profile::growth::<f64>(
                    Allocation::ActionValues,
                    actions.len(),
                    0,
                    q.capacity(),
                );
                for (index, action) in actions.iter().copied().enumerate() {
                    if mask & (1u8 << index) != 0 {
                        q.push(self.descend(
                            apply(&state, actor, action)?,
                            path,
                            PathEdge::ActionOrdinal(index as u8),
                            position,
                            false,
                        )?);
                    }
                }
                #[cfg(feature = "worker-software-profile")]
                let emission_started = software_profile::start();
                let (utility, mut delta) = if mask == full_mask {
                    // Preserve the established arithmetic and trace for full traversals.
                    unit_regrets(&policy, &q)?
                } else {
                    let kept: Vec<_> = policy
                        .iter()
                        .copied()
                        .enumerate()
                        .filter_map(|(index, p)| (mask & (1u8 << index) != 0).then_some(p))
                        .collect();
                    // Every omitted action has exact zero probability, so the
                    // kept policy already sums to one. No renormalization.
                    let (utility, compact) = unit_regrets(&kept, &q)?;
                    let mut compact = compact.into_iter();
                    let delta = (0..actions.len())
                        .map(|index| {
                            if mask & (1u8 << index) != 0 {
                                compact.next().expect("evaluated action")
                            } else {
                                // Transport only. The mask excludes this slot from
                                // the reduction and leaves stored regret bits intact.
                                0.0
                            }
                        })
                        .collect();
                    (utility, delta)
                };
                if policy
                    .iter()
                    .zip(&delta)
                    .map(|(p, d)| p * d)
                    .sum::<f64>()
                    .abs()
                    > 1e-10
                {
                    return Err(TrainError::Numeric("policy weighted delta sum"));
                }
                if position.weight != 1.0 {
                    for d in &mut delta {
                        *d *= position.weight;
                        if !d.is_finite() {
                            return Err(TrainError::Numeric("targeted upstream regret"));
                        }
                    }
                }
                if let Some(telemetry) = &mut self.targeted {
                    telemetry.target(position, self.target.index(), street, &delta)?;
                }
                #[cfg(feature = "worker-software-profile")]
                let delta_lookup_started = software_profile::start();
                let prior = self.rows.regrets(&key, actions)?;
                #[cfg(feature = "worker-software-profile")]
                let delta_lookup_nanos =
                    software_profile::finish(delta_lookup_started, Timer::DeltaLookup, 0);
                let before = prior.map_or_else(|| vec![0.0; actions.len()], |view| view.to_vec());
                let after = before
                    .iter()
                    .zip(&delta)
                    .enumerate()
                    .map(|(index, (a, b))| {
                        if mask & (1u8 << index) != 0 {
                            a + b
                        } else {
                            *a
                        }
                    })
                    .collect();
                if mask == full_mask {
                    self.event(TraceEvent::Target {
                        key: key.clone(),
                        visible_digest,
                        actions: actions.to_vec(),
                        policy,
                        action_values: q,
                        utility,
                        delta: delta.clone(),
                        before,
                        after,
                    })?;
                } else {
                    let mut values = q.into_iter();
                    let action_values = (0..actions.len())
                        .map(|index| {
                            if mask & (1u8 << index) != 0 {
                                values.next()
                            } else {
                                None
                            }
                        })
                        .collect();
                    self.event(TraceEvent::PrunedTarget {
                        key: key.clone(),
                        visible_digest,
                        actions: actions.to_vec(),
                        policy,
                        action_values,
                        utility,
                        delta: delta
                            .iter()
                            .copied()
                            .enumerate()
                            .map(|(index, value)| (mask & (1u8 << index) != 0).then_some(value))
                            .collect(),
                        before,
                        after,
                    })?;
                }
                let row = Row {
                    actions: actions.to_vec(),
                    regrets: delta,
                };
                self.charge(
                    map::row_charge(&key, &row)?
                        .checked_mul(2)
                        .ok_or(TrainError::Numeric("update bytes"))?,
                )?;
                #[cfg(feature = "worker-software-profile")]
                let prior_capacity = self.updates.capacity();
                self.updates
                    .try_reserve(1)
                    .map_err(|_| TrainError::Limit("delta allocation"))?;
                #[cfg(feature = "worker-software-profile")]
                if self.updates.len() == prior_capacity {
                    software_profile::growth::<DeltaRow>(
                        Allocation::DeltaRows,
                        1,
                        prior_capacity,
                        self.updates.capacity(),
                    );
                }
                if self.pruning.is_some() {
                    if self.masks.len() == self.masks.capacity() {
                        let next_capacity = self
                            .masks
                            .capacity()
                            .max(16)
                            .checked_mul(2)
                            .ok_or(TrainError::Limit("pruning mask capacity"))?;
                        self.charge(next_capacity)?;
                        self.masks
                            .try_reserve_exact(next_capacity - self.masks.len())
                            .map_err(|_| TrainError::Limit("pruning masks"))?;
                        if self.masks.capacity() > next_capacity {
                            self.charge(self.masks.capacity() - next_capacity)?;
                        }
                    }
                    self.masks.push(mask);
                }
                self.updates.push(DeltaRow {
                    key,
                    actions: row.actions,
                    deltas: row.regrets,
                });
                #[cfg(feature = "worker-software-profile")]
                software_profile::finish(
                    emission_started,
                    Timer::DeltaEmission,
                    delta_lookup_nanos,
                );
                Ok(utility)
            }
        }
    }
}
