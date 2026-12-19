//! Resident execution of the unchanged serial reference walk.
use crate::{
    DecisionKey, PathEdge, Row, RunLimits, SerialRun, TrainError, adapter, map,
    serial::{self, FrozenRows, RunCounters, RunIdentity, TraceEvent},
};
use rinnegan_abstraction::{artifact::VerifiedArtifact, cache::AssignmentCache};
use rinnegan_cards::{Deal, deal};
use rinnegan_game::{Action, Chips, Seat, Street, ValidatedRules};
use rinnegan_store::{
    Edge, StoreError,
    arena::{ActionToken, LogicalKey, LogicalRow, Namespace, ResidentStore, StoreReport, Update},
    capacity::ResidentLimits,
};
use serde::Serialize;

fn capacity(component: &'static str, required: usize, available: usize) -> Result<(), TrainError> {
    if required > available {
        return Err(StoreError::Capacity {
            component,
            shard: None,
            required: required as u64,
            available: available as u64,
        }
        .into());
    }
    Ok(())
}

pub fn namespace(identity: RunIdentity) -> Namespace {
    Namespace {
        rules: identity.rules,
        menu: identity.menu,
        artifact: identity.artifact,
        buckets: [169, 4, 4, 4],
    }
}

fn action_token(action: Action) -> ActionToken {
    let (tag, total) = match action {
        Action::Fold => (0, 0),
        Action::Check => (1, 0),
        Action::Call => (2, 0),
        Action::RaiseTo(chips) => (3, chips.get()),
    };
    ActionToken { tag, total }
}

fn actions_from_tokens(tokens: &[ActionToken]) -> Result<Vec<Action>, TrainError> {
    tokens
        .iter()
        .map(|token| match (token.tag, token.total) {
            (0, 0) => Ok(Action::Fold),
            (1, 0) => Ok(Action::Check),
            (2, 0) => Ok(Action::Call),
            (3, total) => Ok(Action::RaiseTo(Chips::new(total))),
            _ => Err(TrainError::Invalid("resident action token")),
        })
        .collect()
}

fn to_key(key: &DecisionKey) -> LogicalKey {
    LogicalKey {
        actor: key.actor.index() as u8,
        street: map::street_index(key.street) as u8,
        bucket: key.bucket,
        path: key
            .path
            .iter()
            .map(|edge| match *edge {
                PathEdge::ActionOrdinal(a) => Edge::Action(a),
                PathEdge::Street(s) => Edge::Street(map::street_index(s) as u8),
            })
            .collect(),
    }
}

fn street(index: u8) -> Result<Street, TrainError> {
    match index {
        0 => Ok(Street::Preflop),
        1 => Ok(Street::Flop),
        2 => Ok(Street::Turn),
        3 => Ok(Street::River),
        _ => Err(TrainError::Invalid("resident street")),
    }
}

fn from_key(key: LogicalKey) -> Result<DecisionKey, TrainError> {
    Ok(DecisionKey {
        actor: *Seat::ORDER
            .get(usize::from(key.actor))
            .ok_or(TrainError::Invalid("resident actor"))?,
        street: street(key.street)?,
        bucket: key.bucket,
        path: key
            .path
            .into_iter()
            .map(|edge| match edge {
                Edge::Action(a) => Ok(PathEdge::ActionOrdinal(a)),
                Edge::Street(s) => Ok(PathEdge::Street(street(s)?)),
            })
            .collect::<Result<Vec<_>, TrainError>>()?
            .into_boxed_slice()
            .into_vec(),
    })
}

fn logical_row(key: &DecisionKey, row: &Row) -> LogicalRow {
    LogicalRow {
        key: to_key(key),
        actions: row.actions.iter().copied().map(action_token).collect(),
        regrets: row.regrets.clone(),
    }
}

struct ResidentReader<'a>(&'a ResidentStore);
impl FrozenRows for ResidentReader<'_> {
    fn regrets(&self, key: &DecisionKey, actions: &[Action]) -> Result<Option<&[f64]>, TrainError> {
        let key = to_key(key);
        let tokens: Vec<_> = actions.iter().copied().map(action_token).collect();
        Ok(self.0.read(&key, &tokens)?)
    }
}

/// Report only the independently traversed pass. Physical capacities are
/// exposed separately from reference-format comparison state.
#[derive(Debug, Serialize)]
pub struct ResidentPassReport {
    pub pass: u64,
    pub target: Seat,
    pub utility: f64,
    pub counters: RunCounters,
    pub peak_scratch_bytes: usize,
    pub trace_digest: String,
    pub trace: Vec<TraceEvent>,
}

pub struct ResidentRun {
    identity: RunIdentity,
    limits: RunLimits,
    resident_limits: ResidentLimits,
    store: ResidentStore,
    seat_passes: [u64; 6],
    counters: RunCounters,
    import_scratch_bytes: usize,
    peak_worker_bytes: usize,
    card_bytes: usize,
}

// The embedded prefix and shard metadata belongs to the history and index
// categories respectively. Only the remaining inline bytes count as Other.
const COORDINATOR_METADATA: usize = size_of::<ResidentRun>() - size_of::<ResidentStore>();
const RESIDENT_OTHER_METADATA: usize = COORDINATOR_METADATA + ResidentStore::other_metadata_bytes();

impl ResidentRun {
    pub fn new(
        identity: RunIdentity,
        limits: RunLimits,
        resident_limits: ResidentLimits,
    ) -> Result<Self, TrainError> {
        // Validate identical logical metadata once using the empty oracle state.
        SerialRun::new(identity, limits)?;
        capacity(
            "workers",
            limits.scratch_bytes,
            resident_limits.ledger.workers,
        )?;
        capacity("cards", limits.cache_bytes, resident_limits.ledger.cards)?;
        capacity("history depth", limits.max_path, resident_limits.max_depth)?;
        capacity(
            "other",
            RESIDENT_OTHER_METADATA,
            resident_limits.ledger.other,
        )?;
        let store = ResidentStore::new(namespace(identity), resident_limits)?;
        Ok(Self {
            identity,
            limits,
            resident_limits,
            store,
            seat_passes: [0; 6],
            counters: RunCounters::default(),
            import_scratch_bytes: 0,
            peak_worker_bytes: 0,
            card_bytes: 0,
        })
    }

    pub fn from_reference(
        run: &SerialRun,
        rules: &ValidatedRules,
        resident_limits: ResidentLimits,
    ) -> Result<Self, TrainError> {
        run.validate_run()?;
        if run.identity.rules != *rules.fingerprint().as_bytes() {
            return Err(TrainError::Invalid("resident import rules"));
        }
        capacity(
            "workers",
            run.limits.scratch_bytes,
            resident_limits.ledger.workers,
        )?;
        capacity(
            "cards",
            run.limits.cache_bytes,
            resident_limits.ledger.cards,
        )?;
        capacity(
            "history depth",
            run.limits.max_path,
            resident_limits.max_depth,
        )?;
        let usage = map::usage(&run.rows, run.limits)?;
        // Conservative simultaneous overlap: decoded reference rows, logical
        // conversion and store import copy. Store charges slab/preparation
        // capacities independently. Reject before allocating converted rows.
        let overlap = usage
            .bytes
            .checked_mul(3)
            .and_then(|n| n.checked_add(64 * 1024))
            .ok_or(TrainError::Limit("resident import accounting"))?;
        capacity(
            "other",
            overlap
                .checked_add(RESIDENT_OTHER_METADATA)
                .ok_or(TrainError::Limit("resident import accounting"))?,
            resident_limits.ledger.other,
        )?;
        let mut rows = Vec::new();
        rows.try_reserve_exact(run.rows.len())
            .map_err(|_| TrainError::Limit("resident import rows"))?;
        for (key, row) in &run.rows {
            adapter::validate_key_and_actions(key, &row.actions, rules)?;
            rows.push(logical_row(key, row));
        }
        let store = ResidentStore::import(
            namespace(run.identity),
            resident_limits,
            &rows,
            run.next_pass,
            run.next_pass,
        )?;
        Ok(Self {
            identity: run.identity,
            limits: run.limits,
            resident_limits,
            store,
            seat_passes: run.seat_passes,
            counters: run.counters,
            import_scratch_bytes: overlap,
            peak_worker_bytes: 0,
            card_bytes: 0,
        })
    }

    pub fn identity(&self) -> RunIdentity {
        self.identity
    }
    pub fn limits(&self) -> RunLimits {
        self.limits
    }
    pub fn next_pass(&self) -> u64 {
        self.store.next_pass()
    }
    pub fn seat_passes(&self) -> [u64; 6] {
        self.seat_passes
    }
    pub fn counters(&self) -> RunCounters {
        self.counters
    }
    pub fn next_deal(&self) -> Deal {
        deal(self.identity.seed, self.next_pass())
    }
    pub fn generation(&self) -> u64 {
        self.store.generation()
    }
    pub fn import_scratch_bytes(&self) -> usize {
        self.import_scratch_bytes
    }
    pub fn peak_worker_bytes(&self) -> usize {
        self.peak_worker_bytes
    }
    pub fn card_bytes(&self) -> usize {
        self.card_bytes
    }
    pub fn metrics(&self) -> StoreReport {
        let mut report = self.store.report();
        // Include only the bytes outside the embedded resident store. The
        // store already charges its prefix and shard metadata to history/index.
        report.allocated.other = report
            .allocated
            .other
            .checked_add(COORDINATOR_METADATA)
            .expect("inline resident metadata size fits");
        report.live.other = report
            .live
            .other
            .checked_add(COORDINATOR_METADATA)
            .expect("inline resident metadata size fits");
        report
    }

    pub fn run_pass(
        &mut self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
        trace: bool,
    ) -> Result<ResidentPassReport, TrainError> {
        let pass = self.next_pass();
        let card_bytes = model
            .model_bytes()
            .checked_add(model.scratch_bytes())
            .and_then(|n| n.checked_add(cache.stats().bytes))
            .ok_or(TrainError::Limit("resident cards accounting"))?;
        capacity("cards", card_bytes, self.resident_limits.ledger.cards)?;
        let mut draft = serial::walk_pass(
            &ResidentReader(&self.store),
            self.identity,
            self.limits,
            pass,
            rules,
            model,
            cache,
            trace,
        )?;
        // Conversion vectors overlap the original deltas until preparation.
        // Use the reference conservative row charge for the conversion, and
        // keep the worker traversal and explicit store merge bounds distinct.
        let conversion = draft.updates.iter().try_fold(0usize, |sum, update| {
            // Includes logical vector headers/allocator slack and full
            // capacity of their path, action and delta element arrays.
            let bytes = 256usize
                .checked_add(update.key.path.len() * size_of::<Edge>())
                .and_then(|n| n.checked_add(update.actions.len() * size_of::<ActionToken>()))
                .and_then(|n| n.checked_add(update.deltas.len() * size_of::<f64>()))
                .ok_or(TrainError::Limit("resident conversion accounting"))?;
            sum.checked_add(bytes)
                .ok_or(TrainError::Limit("resident conversion accounting"))
        })?;
        let worker_peak = draft
            .scratch_used
            .checked_add(conversion)
            .ok_or(TrainError::Limit("resident worker accounting"))?;
        capacity("workers", worker_peak, self.resident_limits.ledger.workers)?;
        let mut updates = Vec::new();
        updates
            .try_reserve_exact(draft.updates.len())
            .map_err(|_| TrainError::Limit("resident conversion allocation"))?;
        for update in draft.updates {
            adapter::validate_key_and_actions(&update.key, &update.actions, rules)?;
            updates.push(Update {
                key: to_key(&update.key),
                actions: update.actions.iter().copied().map(action_token).collect(),
                deltas: update.deltas,
            });
        }
        let prepared = self
            .store
            .prepare(&updates, self.store.generation(), pass)?;
        for (counter, added) in draft
            .counters
            .streets
            .iter_mut()
            .zip(prepared.new_rows_by_street())
        {
            counter.new_rows = added;
        }
        let counters = self.counters.checked_add(draft.counters)?;
        let target = Seat::ORDER[(pass % 6) as usize];
        let mut seat_passes = self.seat_passes;
        seat_passes[target.index()] = seat_passes[target.index()]
            .checked_add(1)
            .ok_or(TrainError::Numeric("resident seat passes"))?;
        let report = ResidentPassReport {
            pass,
            target,
            utility: draft.utility,
            counters: draft.counters,
            peak_scratch_bytes: worker_peak,
            trace_digest: draft.trace_digest,
            trace: draft.trace,
        };
        self.store.commit(prepared)?;
        self.counters = counters;
        self.seat_passes = seat_passes;
        self.peak_worker_bytes = self.peak_worker_bytes.max(worker_peak);
        self.card_bytes = self.card_bytes.max(card_bytes);
        Ok(report)
    }

    /// Diagnostic/codec bridge only. The hot walk does not expand its backing
    /// store and obtains each row independently through the frozen reader.
    pub fn expansion_scratch_bytes(&self) -> Result<usize, TrainError> {
        // Bound worst-case expanded keys and the temporary logical row vector.
        // No endpoint expansion is required by traversal.
        let count = self.store.row_count();
        count
            .checked_mul(2048)
            .and_then(|n| n.checked_add(64 * 1024))
            .ok_or(TrainError::Limit("resident expansion accounting"))
    }

    pub fn expand_reference(&self) -> Result<SerialRun, TrainError> {
        capacity(
            "other",
            self.expansion_scratch_bytes()?
                .checked_add(RESIDENT_OTHER_METADATA)
                .ok_or(TrainError::Limit("resident expansion accounting"))?,
            self.resident_limits.ledger.other,
        )?;
        let mut result = SerialRun::new(self.identity, self.limits)?;
        result.next_pass = self.next_pass();
        result.seat_passes = self.seat_passes;
        result.counters = self.counters;
        for row in self.store.expand()? {
            let key = from_key(row.key)?;
            let previous = result.rows.insert(
                key,
                Row {
                    actions: actions_from_tokens(&row.actions)?,
                    regrets: row.regrets,
                },
            );
            if previous.is_some() {
                return Err(TrainError::Invalid("duplicate expanded row"));
            }
        }
        result.validate_run()?;
        Ok(result)
    }
}
