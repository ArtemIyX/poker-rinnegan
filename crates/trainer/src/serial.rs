//! One frozen, deterministic external-sampling pass per commit.
use crate::{
    DecisionKey, PathEdge, Row, RunLimits, TrainError, adapter,
    map::{self, DeltaRow, MapUsage, street_index},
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
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunIdentity {
    pub experiment: [u8; 32],
    pub rules: [u8; 32],
    pub menu: [u8; 32],
    pub artifact: [u8; 32],
    pub seed: u64,
    pub stop_after_passes: u64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreetCounters {
    pub target_visits: u64,
    pub opponent_reads: u64,
    pub opponent_misses: u64,
    pub forced: u64,
    pub assignments: u64,
    pub action_slots: u64,
    pub new_rows: u64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCounters {
    pub streets: [StreetCounters; 4],
    pub terminals: u64,
    pub reveals: u64,
    pub showdowns: u64,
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
        for (total, pass) in self.streets.iter_mut().zip(other.streets) {
            add(&mut total.target_visits, pass.target_visits)?;
            add(&mut total.opponent_reads, pass.opponent_reads)?;
            add(&mut total.opponent_misses, pass.opponent_misses)?;
            add(&mut total.forced, pass.forced)?;
            add(&mut total.assignments, pass.assignments)?;
            add(&mut total.action_slots, pass.action_slots)?;
            add(&mut total.new_rows, pass.new_rows)?;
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
        // Each traversal node is one decision, terminal, reveal or showdown.
        // Wide u128 intermediates cover any combination of persisted u64 counts
        // without narrowing, including the product of pass and node limits.
        let mut nodes = u128::from(self.counters.terminals)
            + u128::from(self.counters.reveals)
            + u128::from(self.counters.showdowns);
        let mut leaves = u128::from(self.next_pass);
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
            nodes = nodes
                .checked_add(
                    visits + u128::from(counter.opponent_reads) + u128::from(counter.forced),
                )
                .ok_or(TrainError::Numeric("visit total"))?;
            // External-sampling opponent, forced and chance nodes each have
            // exactly one child; only target menus add multiple leaves.
            leaves = leaves
                .checked_add(slots - visits)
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
        map::usage(&self.rows, self.limits)?;
        Ok(())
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
        self.validate_run()?;
        if self.next_pass >= self.identity.stop_after_passes {
            return Err(TrainError::Invalid("pass exceeds stop boundary"));
        }
        if self.identity.rules != *rules.fingerprint().as_bytes()
            || self.identity.artifact != model.identity()
            || model
                .manifest()
                .streets
                .iter()
                .any(|street| street.buckets != 4)
            || cache.stats().bytes > self.limits.cache_bytes
        {
            return Err(TrainError::Invalid("incompatible trainer input"));
        }
        let pass = self.next_pass;
        let target = Seat::ORDER[(pass % 6) as usize];
        let context = HandContext::new(format!("micro-pass-{pass}"), self.next_deal())?;
        let root = PublicState::with_context(rules, &context)?;
        cache.clear_deal();
        let mut walk = Walk {
            rows: &self.rows,
            context: &context,
            model,
            cache,
            target,
            draws: SeededDraws::new(self.identity.seed, pass),
            limits: self.limits,
            counters: RunCounters::default(),
            nodes: 0,
            scratch_used: 0,
            updates: Vec::new(),
            trace: Vec::new(),
            retain_trace: trace,
            trace_hash: blake3::Hasher::new(),
        };
        // Account for bounded recursion, public-state clones, and path per frame.
        // The exact game depth itself is capped independently.
        walk.charge(
            self.limits
                .max_path
                .checked_mul(4096 + self.limits.max_path * 64)
                .ok_or(TrainError::Limit("scratch depth"))?,
        )?;
        let mut path = Vec::with_capacity(self.limits.max_path);
        let utility = walk.visit(root, &mut path)?;
        let map::Prepared {
            rows: prepared,
            usage: map,
            new_rows,
            peak_scratch: peak_scratch_bytes,
        } = map::prepare(&self.rows, &walk.updates, self.limits, walk.scratch_used)?;
        for (counter, rows) in walk.counters.streets.iter_mut().zip(new_rows) {
            counter.new_rows = rows;
        }
        let counters = self.counters.checked_add(walk.counters)?;
        let next_pass = pass
            .checked_add(1)
            .ok_or(TrainError::Numeric("pass overflow"))?;
        let mut seat_passes = self.seat_passes;
        add(&mut seat_passes[target.index()], 1)?;
        let report = PassReport {
            pass,
            target,
            utility,
            counters: walk.counters,
            map,
            peak_scratch_bytes,
            trace_digest: walk.trace_hash.finalize().to_hex().to_string(),
            trace: walk.trace,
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

struct Walk<'a> {
    rows: &'a BTreeMap<DecisionKey, Row>,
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
    trace: Vec<TraceEvent>,
    retain_trace: bool,
    trace_hash: blake3::Hasher,
}

impl Walk<'_> {
    fn charge(&mut self, bytes: usize) -> Result<(), TrainError> {
        self.scratch_used = self
            .scratch_used
            .checked_add(bytes)
            .ok_or(TrainError::Limit("scratch bytes"))?;
        if self.scratch_used > self.limits.scratch_bytes {
            return Err(TrainError::Limit("scratch bytes"));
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
                    .ok_or(TrainError::Limit("trace bytes"))?,
            )?;
            self.trace
                .try_reserve(1)
                .map_err(|_| TrainError::Limit("trace allocation"))?;
            self.trace.push(event);
        }
        Ok(())
    }
    fn descend(
        &mut self,
        state: PublicState,
        path: &mut Vec<PathEdge>,
        edge: PathEdge,
    ) -> Result<f64, TrainError> {
        if path.len() == self.limits.max_path {
            return Err(TrainError::Limit("path depth"));
        }
        path.push(edge);
        let result = self.visit(state, path);
        path.pop();
        result
    }
    fn visit(&mut self, state: PublicState, path: &mut Vec<PathEdge>) -> Result<f64, TrainError> {
        add(&mut self.nodes, 1)?;
        if self.nodes > self.limits.max_nodes {
            return Err(TrainError::Limit("node count"));
        }
        let street = street_index(state.snapshot().street);
        match &state.snapshot().phase {
            Phase::Terminal { settlement } => {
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
                Ok(settlement.utilities[self.target.index()] as f64)
            }
            Phase::Chance { next_street } => {
                add(&mut self.counters.reveals, 1)?;
                self.event(TraceEvent::Reveal { path: path.clone() })?;
                self.descend(
                    reveal_next(&state, self.context)?,
                    path,
                    PathEdge::Street(*next_street),
                )
            }
            Phase::Showdown => {
                add(&mut self.counters.showdowns, 1)?;
                self.visit(settle(&state, self.context)?, path)
            }
            Phase::Betting { actor } => {
                let actor = *actor;
                let menu = MenuId::SmallV1.generate(&state, actor)?;
                let actions = menu.actions();
                if menu.is_forced() {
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
                    );
                }
                let input = adapter::observation(&state, self.context, actor)?;
                let key = DecisionKey {
                    path: path.clone(),
                    street: input.street(),
                    actor,
                    bucket: adapter::bucket(self.model, self.cache, &input)?,
                };
                let mut visible = blake3::Hasher::new();
                visible.update(input.canonical().as_bytes());
                visible.update(&serde_json::to_vec(&key)?);
                let visible_digest = visible.finalize().to_hex().to_string();
                let (policy, miss) = map::policy(self.rows, &key, actions)?;
                add(&mut self.counters.streets[street].assignments, 1)?;
                if actor != self.target {
                    add(&mut self.counters.streets[street].opponent_reads, 1)?;
                    add(
                        &mut self.counters.streets[street].opponent_misses,
                        u64::from(miss),
                    )?;
                    let choice = self.draws.draw(DrawKind::Opponent, &policy)?;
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
                    );
                }
                add(&mut self.counters.streets[street].target_visits, 1)?;
                add(
                    &mut self.counters.streets[street].action_slots,
                    actions.len() as u64,
                )?;
                let mut q = Vec::with_capacity(actions.len());
                for (index, action) in actions.iter().copied().enumerate() {
                    q.push(self.descend(
                        apply(&state, actor, action)?,
                        path,
                        PathEdge::ActionOrdinal(index as u8),
                    )?);
                }
                let (utility, delta) = unit_regrets(&policy, &q)?;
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
                let before = self
                    .rows
                    .get(&key)
                    .map_or_else(|| vec![0.0; actions.len()], |row| row.regrets.clone());
                let after = before.iter().zip(&delta).map(|(a, b)| a + b).collect();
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
                let row = Row {
                    actions: actions.to_vec(),
                    regrets: delta,
                };
                self.charge(
                    map::row_charge(&key, &row)?
                        .checked_mul(2)
                        .ok_or(TrainError::Limit("update bytes"))?,
                )?;
                self.updates
                    .try_reserve(1)
                    .map_err(|_| TrainError::Limit("delta allocation"))?;
                self.updates.push(DeltaRow {
                    key,
                    actions: row.actions,
                    deltas: row.regrets,
                });
                Ok(utility)
            }
        }
    }
}
