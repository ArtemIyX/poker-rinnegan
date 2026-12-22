//! Visible-card lookup and public replay, independent of trainer state.
use std::{
    mem::size_of,
    num::NonZeroU64,
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use rinnegan_abstraction::{
    CardIdentityError, CardInput, MenuError, MenuId,
    artifact::{ArtifactError, VerifiedArtifact},
};
use rinnegan_cards::{Card, Stream, StreamDomain, deal};
use rinnegan_game::{
    Action, ActionError, HandContext, ObservationError, Phase, PublicEvent, PublicState, Seat,
    Settlement, Street, ValidatedRules, apply, legal_actions, observe_actor, reveal_next,
    reveal_public, settle,
};
use rinnegan_store::policy::{DecisionKey, LookupCategory, PathEdge, street_index};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::codec::{Blueprint, BlueprintError, RowMatch, WorkerSession};

/// The only private information accepted belongs to the current acting seat.
/// Events carry the actual paid totals and board reveals for checked replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisibleQuery {
    pub actor: Seat,
    pub street: Street,
    pub hole_cards: [Card; 2],
    pub board: Vec<Card>,
    pub history: Vec<PublicEvent>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lookup {
    pub category: LookupCategory,
    pub key: Option<DecisionKey>,
    pub actions: Vec<Action>,
    pub probabilities: Vec<f64>,
    pub street_policy_id: String,
    pub blueprint_digest: String,
}

#[derive(Debug, Error)]
pub enum LookupError {
    #[error("incompatible blueprint: {0}")]
    Incompatible(&'static str),
    #[error("invalid visible query: {0}")]
    Invalid(&'static str),
    #[error("legal action is outside the blueprint menu: {0:?}")]
    OffTree(Action),
    #[error("reader capacity exceeded")]
    Capacity,
    #[error(transparent)]
    Game(#[from] ActionError),
    #[error(transparent)]
    Card(#[from] CardIdentityError),
    #[error(transparent)]
    Model(#[from] ArtifactError),
    #[error(transparent)]
    Menu(#[from] MenuError),
    #[error(transparent)]
    Observation(#[from] ObservationError),
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
}

impl VisibleQuery {
    /// Project a trusted simulation state, discarding the private deal and
    /// retaining exactly the current actor's observable cards and events.
    pub fn from_hand(state: &PublicState, context: &HandContext) -> Result<Self, LookupError> {
        let snapshot = state.snapshot();
        let actor = snapshot
            .phase
            .actor()
            .ok_or(LookupError::Invalid("betting decision required"))?;
        let observation = observe_actor(state, context.deal(), actor)?;
        Ok(Self {
            actor,
            street: snapshot.street,
            hole_cards: observation.cards().hole_cards(),
            board: snapshot.board.clone(),
            history: snapshot.history.clone(),
        })
    }

    /// Check all public event fields using the real game rules, including
    /// sequence, actor, street, transfer, resulting total and reveal cards.
    pub fn replay(
        &self,
        rules: &ValidatedRules,
        max_path: usize,
    ) -> Result<(PublicState, Vec<PathEdge>, CardInput), LookupError> {
        if self.history.len() > max_path {
            return Err(LookupError::Capacity);
        }
        let input = CardInput::new(self.street, self.hole_cards, &self.board)?;
        let (state, path) = self.replay_public(rules)?;
        Ok((state, path, input))
    }

    fn replay_public(
        &self,
        rules: &ValidatedRules,
    ) -> Result<(PublicState, Vec<PathEdge>), LookupError> {
        let mut state = PublicState::new(rules)?;
        let mut path = Vec::new();
        path.try_reserve_exact(self.history.len())
            .map_err(|_| LookupError::Capacity)?;
        let mut off_tree = None;
        for event in &self.history {
            state = match event {
                PublicEvent::Action(action) => {
                    if !legal_actions(&state, action.actor)?.contains(action.action) {
                        return Err(LookupError::Invalid("illegal observed action"));
                    }
                    let menu = MenuId::SmallV1.generate(&state, action.actor)?;
                    if let Some(ordinal) = menu
                        .actions()
                        .iter()
                        .position(|candidate| *candidate == action.action)
                    {
                        path.push(PathEdge::ActionOrdinal(ordinal as u8));
                    } else {
                        off_tree.get_or_insert(action.action);
                    }
                    apply(&state, action.actor, action.action)?
                }
                PublicEvent::Reveal { street, board, .. } => {
                    if !self.board.starts_with(board) {
                        return Err(LookupError::Invalid("reveal contradicts visible board"));
                    }
                    path.push(PathEdge::Street(*street));
                    reveal_public(&state, *street, board)?
                }
                PublicEvent::Settlement { .. } => {
                    return Err(LookupError::Invalid("settlement event in betting history"));
                }
            };
            if state.snapshot().history.last() != Some(event) {
                return Err(LookupError::Invalid("public event does not match replay"));
            }
        }
        let actual = state.snapshot();
        if actual.street != self.street
            || actual.phase.actor() != Some(self.actor)
            || actual.board != self.board
        {
            return Err(LookupError::Invalid(
                "public decision does not match replay",
            ));
        }
        if let Some(action) = off_tree {
            return Err(LookupError::OffTree(action));
        }
        Ok((state, path))
    }

    fn same_public_decision(&self, other: &Self) -> bool {
        self.actor == other.actor
            && self.street == other.street
            && self.board == other.board
            && self.history == other.history
    }
}

fn uniform(width: usize) -> Vec<f64> {
    vec![1.0 / width as f64; width]
}

// Reachable six-seat decisions have at least two legal actions. This generic
// one-action case remains explicit for compatible forced descriptors.
fn forced(
    actions: &[Action],
) -> Result<(LookupCategory, Option<DecisionKey>, Vec<f64>), LookupError> {
    if actions.len() != 1 {
        return Err(LookupError::Invalid("forced menu width"));
    }
    Ok((LookupCategory::Forced, None, vec![1.0]))
}

impl Blueprint {
    pub fn check_environment(
        &self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<(), LookupError> {
        let metadata = self.metadata();
        let identity = &metadata.source.identity;
        if identity.rules != *rules.fingerprint().as_bytes()
            || identity.artifact != model.identity()
            || identity.menu != *MenuId::SmallV1.digest().as_bytes()
            || metadata.buckets
                != model
                    .manifest()
                    .streets
                    .each_ref()
                    .map(|street| street.buckets)
        {
            return Err(LookupError::Incompatible(
                "rules, menu or card artifact identity",
            ));
        }
        if model.model_bytes() > self.limits().card_model_bytes {
            return Err(LookupError::Capacity);
        }
        Ok(())
    }

    /// Conservative reservation for the live replay and one cloned transition,
    /// path and decoded row, plus the model's declared feature scratch.
    pub fn query_scratch_bytes(
        &self,
        event_count: usize,
        model: &VerifiedArtifact,
    ) -> Result<usize, LookupError> {
        event_count
            .checked_mul(
                4 * (size_of::<PublicEvent>() + 5 * size_of::<Card>() + size_of::<PathEdge>()),
            )
            .and_then(|bytes| bytes.checked_add(4096))
            .and_then(|bytes| bytes.checked_add(model.scratch_bytes()))
            .ok_or(LookupError::Capacity)
    }

    pub fn lookup(
        &self,
        query: &VisibleQuery,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<Lookup, LookupError> {
        self.lookup_with_find(query, rules, model, true, |key| self.find(key))
    }

    fn check_query_capacity(
        &self,
        query: &VisibleQuery,
        model: &VerifiedArtifact,
    ) -> Result<(), LookupError> {
        if query.history.len() > self.limits().max_path
            || self.query_scratch_bytes(query.history.len(), model)? > self.limits().scratch_bytes
        {
            return Err(LookupError::Capacity);
        }
        Ok(())
    }

    fn lookup_with_find(
        &self,
        query: &VisibleQuery,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        reserve: bool,
        find: impl FnMut(&DecisionKey) -> Result<RowMatch, BlueprintError>,
    ) -> Result<Lookup, LookupError> {
        self.check_environment(rules, model)?;
        self.check_query_capacity(query, model)?;
        let _reservation = if reserve && self.runtime_options().is_some() {
            let bytes = self
                .query_scratch_bytes(query.history.len(), model)?
                .checked_add(model.model_bytes())
                .ok_or(LookupError::Capacity)?;
            Some(
                self.reserve_runtime_bytes(bytes)
                    .map_err(|_| LookupError::Capacity)?,
            )
        } else {
            None
        };
        let (state, path, input) = query.replay(rules, self.limits().max_path)?;
        let menu = MenuId::SmallV1.generate(&state, query.actor)?;
        self.lookup_prepared(
            query,
            path,
            &input,
            menu.actions(),
            menu.is_forced(),
            model,
            find,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn lookup_prepared(
        &self,
        query: &VisibleQuery,
        path: Vec<PathEdge>,
        input: &CardInput,
        actions: &[Action],
        is_forced: bool,
        model: &VerifiedArtifact,
        mut find: impl FnMut(&DecisionKey) -> Result<RowMatch, BlueprintError>,
    ) -> Result<Lookup, LookupError> {
        let (category, key, probabilities) = if is_forced {
            forced(actions)?
        } else {
            let key = DecisionKey {
                path,
                street: query.street,
                actor: query.actor,
                bucket: model.assign(input)?.bucket,
            };
            let (category, probabilities) = Self::classify(find(&key)?, actions)?;
            (category, Some(key), probabilities)
        };
        Ok(self.make_lookup(query, actions, category, key, probabilities))
    }

    fn make_lookup(
        &self,
        query: &VisibleQuery,
        actions: &[Action],
        category: LookupCategory,
        key: Option<DecisionKey>,
        probabilities: Vec<f64>,
    ) -> Lookup {
        Lookup {
            category,
            key,
            actions: actions.to_vec(),
            probabilities,
            street_policy_id: self.metadata().street_policy_ids[street_index(query.street)].clone(),
            blueprint_digest: self.digest().to_owned(),
        }
    }

    fn classify(
        matched: RowMatch,
        actions: &[Action],
    ) -> Result<(LookupCategory, Vec<f64>), LookupError> {
        Ok(match matched {
            RowMatch::Exact(row) => {
                if row.actions != actions {
                    return Err(LookupError::Incompatible("regenerated action ordering"));
                }
                if row.undefined_average {
                    (LookupCategory::UndefinedAverage, uniform(actions.len()))
                } else {
                    (LookupCategory::Exact, row.probabilities.decode()?)
                }
            }
            RowMatch::UnseenBucket(known_actions) => {
                if known_actions != actions {
                    return Err(LookupError::Incompatible("regenerated action ordering"));
                }
                (LookupCategory::UnseenBucket, uniform(actions.len()))
            }
            RowMatch::UnseenHistory => (LookupCategory::UnseenHistory, uniform(actions.len())),
        })
    }
}

pub const MAX_BATCH_QUERIES: usize = 128;

impl Blueprint {
    /// A bounded batch with one ordered result per request, including duplicates and errors.
    pub fn lookup_batch(
        &self,
        queries: &[VisibleQuery],
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<Vec<Result<Lookup, LookupError>>, LookupError> {
        if queries.len() > MAX_BATCH_QUERIES {
            return Err(LookupError::Capacity);
        }
        self.worker()?.lookup_batch(queries, rules, model)
    }
}

impl WorkerSession<'_> {
    pub fn lookup(
        &mut self,
        query: &VisibleQuery,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<Lookup, LookupError> {
        self.blueprint()
            .lookup_with_find(query, rules, model, true, |key| self.find(key))
    }

    /// Keep a successful public replay for adjacent same-board range requests.
    /// Private cards and model assignment are independently checked for every item.
    pub fn lookup_batch(
        &mut self,
        queries: &[VisibleQuery],
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<Vec<Result<Lookup, LookupError>>, LookupError> {
        if queries.len() > MAX_BATCH_QUERIES {
            return Err(LookupError::Capacity);
        }
        let _reservation = if queries.is_empty() {
            None
        } else {
            let memory = replay_memory(self.blueprint(), model, 1, queries.len())?;
            Some(
                self.blueprint()
                    .reserve_runtime_bytes(memory.reserved_bytes)
                    .map_err(|_| LookupError::Capacity)?,
            )
        };
        self.lookup_batch_reserved(queries, rules, model)
    }

    fn lookup_batch_reserved(
        &mut self,
        queries: &[VisibleQuery],
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<Vec<Result<Lookup, LookupError>>, LookupError> {
        enum BatchItem<'a> {
            Complete(Lookup),
            Search(&'a VisibleQuery, Vec<Action>),
        }
        struct PublicReplay<'a> {
            query: &'a VisibleQuery,
            path: Vec<PathEdge>,
            actions: Vec<Action>,
            forced: bool,
        }
        let blueprint = self.blueprint();
        let mut prepared = Vec::new();
        let mut keys = Vec::new();
        prepared
            .try_reserve_exact(queries.len())
            .map_err(|_| LookupError::Capacity)?;
        keys.try_reserve_exact(queries.len())
            .map_err(|_| LookupError::Capacity)?;
        let mut public: Option<PublicReplay<'_>> = None;
        for query in queries {
            prepared.push((|| {
                blueprint.check_environment(rules, model)?;
                blueprint.check_query_capacity(query, model)?;
                let input = CardInput::new(query.street, query.hole_cards, &query.board)?;
                if public
                    .as_ref()
                    .is_none_or(|previous| !query.same_public_decision(previous.query))
                {
                    let (state, path) = query.replay_public(rules)?;
                    let menu = MenuId::SmallV1.generate(&state, query.actor)?;
                    public = Some(PublicReplay {
                        query,
                        path,
                        actions: menu.actions().to_vec(),
                        forced: menu.is_forced(),
                    });
                }
                let public = public
                    .as_ref()
                    .ok_or(LookupError::Invalid("missing prepared public query"))?;
                if public.forced {
                    let (category, key, probabilities) = forced(&public.actions)?;
                    return Ok(BatchItem::Complete(blueprint.make_lookup(
                        query,
                        &public.actions,
                        category,
                        key,
                        probabilities,
                    )));
                }
                let key = DecisionKey {
                    path: public.path.clone(),
                    street: query.street,
                    actor: query.actor,
                    bucket: model.assign(&input)?.bucket,
                };
                keys.push(key);
                Ok(BatchItem::Search(query, public.actions.clone()))
            })());
        }
        let found = if keys.is_empty() {
            Vec::new()
        } else {
            self.find_batch(&keys)?
        };
        let mut matches = found.into_iter().zip(keys);
        prepared
            .into_iter()
            .map(|item| match item {
                Ok(BatchItem::Complete(lookup)) => Ok(Ok(lookup)),
                Ok(BatchItem::Search(query, actions)) => {
                    let (matched, key) = matches
                        .next()
                        .ok_or(LookupError::Invalid("missing batched search result"))?;
                    Ok((|| {
                        let (category, probabilities) = Blueprint::classify(matched?, &actions)?;
                        Ok(blueprint.make_lookup(
                            query,
                            &actions,
                            category,
                            Some(key),
                            probabilities,
                        ))
                    })())
                }
                Err(error) => Ok(Err(error)),
            })
            .collect()
    }
}

#[derive(Debug, Default, Serialize)]
pub struct ReplayWorkerStats {
    pub requests: usize,
    pub service_seconds: f64,
}

#[derive(Debug, Serialize)]
pub struct ReplayMemory {
    pub model_bytes: usize,
    pub query_scratch_bytes: usize,
    pub batch_buffer_bytes: usize,
    pub reserved_bytes: usize,
}

/// Estimate the maximum live replay scratch and bounded input/key/result window.
/// Runtime readers reject estimates exceeding their currently available headroom.
pub fn replay_memory(
    blueprint: &Blueprint,
    model: &VerifiedArtifact,
    workers: usize,
    batch_size: usize,
) -> Result<ReplayMemory, LookupError> {
    if !(1..=32).contains(&workers) || !(1..=MAX_BATCH_QUERIES).contains(&batch_size) {
        return Err(LookupError::Capacity);
    }
    let query_scratch_bytes = blueprint
        .query_scratch_bytes(blueprint.limits().max_path, model)?
        .min(blueprint.limits().scratch_bytes)
        .checked_mul(workers)
        .ok_or(LookupError::Capacity)?;
    // Account for allocator slack, the visible history, the prepared search key,
    // grouped row probes, and ordered results until the window is consumed.
    let per_item = blueprint
        .limits()
        .max_path
        .checked_mul(4 * (size_of::<PublicEvent>() + 5 * size_of::<Card>() + size_of::<PathEdge>()))
        .and_then(|bytes| bytes.checked_add(4096))
        .ok_or(LookupError::Capacity)?;
    let batch_buffer_bytes = per_item
        .checked_mul(workers)
        .and_then(|bytes| bytes.checked_mul(batch_size))
        .ok_or(LookupError::Capacity)?;
    let model_bytes = model.model_bytes();
    let reserved_bytes = model_bytes
        .checked_add(query_scratch_bytes)
        .and_then(|bytes| bytes.checked_add(batch_buffer_bytes))
        .ok_or(LookupError::Capacity)?;
    if blueprint
        .runtime_headroom_bytes()?
        .is_some_and(|available| reserved_bytes > available)
    {
        return Err(LookupError::Capacity);
    }
    Ok(ReplayMemory {
        model_bytes,
        query_scratch_bytes,
        batch_buffer_bytes,
        reserved_bytes,
    })
}

#[derive(Debug, Serialize)]
pub struct ReplayStats {
    pub workers: Vec<ReplayWorkerStats>,
    pub memory: ReplayMemory,
    /// Sum of dispatch-to-completion intervals; excludes corpus parsing and output hashing.
    pub elapsed_seconds: f64,
}

#[derive(Default)]
struct StartGate {
    state: Mutex<Option<bool>>,
    changed: Condvar,
}

impl StartGate {
    fn set(&self, run: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.is_none() {
            *state = Some(run);
            self.changed.notify_all();
        }
    }
    fn wait(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = self
            .changed
            .wait_while(state, |state| state.is_none())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *state == Some(true)
    }
}

struct StartSignal(Arc<StartGate>);
impl Drop for StartSignal {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

enum ReplayRequest {
    Query(VisibleQuery),
    Complete(Result<Lookup, LookupError>),
}

struct ReplayWork {
    queries: Vec<ReplayRequest>,
    queued_at: Vec<Instant>,
    start: Arc<StartGate>,
}

struct ReplayCompletion {
    results: Vec<Result<Lookup, LookupError>>,
    latency_ns: Vec<u64>,
    service: Duration,
}

type ReplayLane = (
    SyncSender<ReplayWork>,
    Receiver<Result<ReplayCompletion, LookupError>>,
);

fn run_replay_requests(
    session: &mut WorkerSession<'_>,
    requests: Vec<ReplayRequest>,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
) -> Result<Vec<Result<Lookup, LookupError>>, LookupError> {
    let mut queries = Vec::with_capacity(requests.len());
    let slots: Vec<_> = requests
        .into_iter()
        .map(|request| match request {
            ReplayRequest::Query(query) => {
                queries.push(query);
                None
            }
            ReplayRequest::Complete(result) => Some(result),
        })
        .collect();
    let mut results = match queries.as_slice() {
        [] => Vec::new(),
        [query] => vec![
            session
                .blueprint()
                .lookup_with_find(query, rules, model, false, |key| session.find(key)),
        ],
        _ => session.lookup_batch_reserved(&queries, rules, model)?,
    }
    .into_iter();
    slots
        .into_iter()
        .map(|slot| {
            slot.or_else(|| results.next())
                .ok_or(LookupError::Invalid("missing replay result"))
        })
        .collect()
}

fn queue_request(
    blueprint: &Blueprint,
    mut query: VisibleQuery,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
) -> ReplayRequest {
    // Oversized malformed histories must not accumulate in the bounded worker window.
    // Evaluate them immediately through the scalar path to preserve error precedence.
    if query.history.len() > blueprint.limits().max_path
        || query.board.len() > 5
        || query.history.iter().any(|event| match event {
            PublicEvent::Reveal { board, .. } => board.len() > 5,
            PublicEvent::Settlement { .. } => true,
            PublicEvent::Action(_) => false,
        })
    {
        return ReplayRequest::Complete(blueprint.lookup_with_find(
            &query,
            rules,
            model,
            false,
            |key| blueprint.find(key),
        ));
    }
    if query.history.capacity() > 2 * query.history.len() {
        query.history.shrink_to_fit();
    }
    if query.board.capacity() > 2 * query.board.len() {
        query.board.shrink_to_fit();
    }
    for event in &mut query.history {
        if let PublicEvent::Reveal { board, .. } = event
            && board.capacity() > 2 * board.len()
        {
            board.shrink_to_fit();
        }
    }
    ReplayRequest::Query(query)
}

/// Stream bounded windows of work through persistent sessions. The source invokes
/// `submit` in its input order. The sink receives that same order, including
/// individual failures and duplicates. Each full window contains one batch per lane.
pub fn replay_stream<E: From<LookupError>>(
    blueprint: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    workers: usize,
    batch_size: usize,
    source: impl FnOnce(&mut dyn FnMut(VisibleQuery) -> Result<(), E>) -> Result<(), E>,
    mut visit: impl FnMut(usize, Result<Lookup, LookupError>, u64) -> Result<(), E>,
) -> Result<ReplayStats, E> {
    if !(1..=32).contains(&workers) || ![1, 8, 32, 128].contains(&batch_size) {
        return Err(LookupError::Capacity.into());
    }
    let memory = replay_memory(blueprint, model, workers, batch_size)?;
    let _reservation = blueprint
        .reserve_runtime_bytes(memory.reserved_bytes)
        .map_err(|_| LookupError::Capacity)?;
    let mut sessions = Vec::new();
    for _ in 0..workers {
        sessions.push(blueprint.worker().map_err(LookupError::from)?);
    }
    thread::scope(|scope| {
        let mut lanes: Vec<ReplayLane> = Vec::new();
        let mut handles = Vec::new();
        for (lane, mut session) in sessions.into_iter().enumerate() {
            let (send, receive) = mpsc::sync_channel::<ReplayWork>(0);
            let (reply, result) = mpsc::sync_channel(1);
            let handle = thread::Builder::new()
                .name(format!("blueprint-query-{lane}"))
                .stack_size(crate::codec::WORKER_STACK_BYTES)
                .spawn_scoped(scope, move || {
                    while let Ok(work) = receive.recv() {
                        if !work.start.wait() {
                            continue;
                        }
                        let before = Instant::now();
                        let results = run_replay_requests(&mut session, work.queries, rules, model);
                        let service = before.elapsed();
                        let completed = Instant::now();
                        let latency_ns = work
                            .queued_at
                            .iter()
                            .map(|queued| {
                                completed
                                    .duration_since(*queued)
                                    .as_nanos()
                                    .min(u128::from(u64::MAX))
                                    as u64
                            })
                            .collect();
                        if reply
                            .send(results.map(|results| ReplayCompletion {
                                results,
                                latency_ns,
                                service,
                            }))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .map_err(|error| LookupError::Blueprint(BlueprintError::Io(error)))?;
            lanes.push((send, result));
            handles.push(handle);
        }
        let mut stats = ReplayStats {
            workers: (0..workers).map(|_| ReplayWorkerStats::default()).collect(),
            elapsed_seconds: 0.0,
            memory,
        };
        let disconnected = || LookupError::Invalid("query worker disconnected");
        let mut request_id = 0;
        let mut pending = Vec::with_capacity(workers * batch_size);
        let mut flush = |pending: &mut Vec<(ReplayRequest, Instant)>| -> Result<(), E> {
            if pending.is_empty() {
                return Ok(());
            }
            let used = pending.len().div_ceil(batch_size);
            let signal = StartSignal(Arc::new(StartGate::default()));
            let started = Instant::now();
            let mut work = pending.drain(..);
            for (sender, _) in lanes.iter().take(used) {
                let (queries, queued_at) = work.by_ref().take(batch_size).unzip();
                sender
                    .send(ReplayWork {
                        queries,
                        queued_at,
                        start: signal.0.clone(),
                    })
                    .map_err(|_| disconnected())?;
            }
            signal.0.set(true);
            let mut completed = Vec::with_capacity(used);
            for (_, receiver) in lanes.iter().take(used) {
                completed.push(receiver.recv().map_err(|_| disconnected())??);
            }
            stats.elapsed_seconds += started.elapsed().as_secs_f64();
            for (lane, batch) in completed.into_iter().enumerate() {
                stats.workers[lane].requests += batch.results.len();
                stats.workers[lane].service_seconds += batch.service.as_secs_f64();
                for (result, latency) in batch.results.into_iter().zip(batch.latency_ns) {
                    visit(request_id, result, latency)?;
                    request_id += 1;
                }
            }
            Ok(())
        };
        let result = source(&mut |query| {
            let submitted = Instant::now();
            pending.push((queue_request(blueprint, query, rules, model), submitted));
            if pending.len() == workers * batch_size {
                flush(&mut pending)?;
            }
            Ok(())
        })
        .and_then(|()| flush(&mut pending));
        drop(lanes);
        for handle in handles {
            handle
                .join()
                .map_err(|_| LookupError::Invalid("query worker panic"))?;
        }
        result?;
        Ok(stats)
    })
}

/// Ordered result replay over an existing slice without retaining another corpus.
pub fn replay_parallel(
    blueprint: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    queries: &[VisibleQuery],
    workers: usize,
    batch_size: usize,
    mut visit: impl FnMut(usize, Result<Lookup, LookupError>) -> Result<(), LookupError>,
) -> Result<(), LookupError> {
    replay_stream(
        blueprint,
        rules,
        model,
        workers,
        batch_size,
        |submit| {
            for query in queries {
                submit(query.clone())?;
            }
            Ok(())
        },
        |id, result, _| visit(id, result),
    )?;
    Ok(())
}

/// Fully replayable receipt for one hand. Only the simulator owns the deal.
#[derive(Debug, PartialEq, Serialize)]
pub struct DetachedHand {
    pub seed: u64,
    pub decisions: Vec<Lookup>,
    pub history: Vec<PublicEvent>,
    pub settlement: Settlement,
}

fn sample_action(lookup: &Lookup, stream: &mut Stream) -> Result<Action, LookupError> {
    let draw = (stream.next_u64() >> 11) as f64 / (1_u64 << 53) as f64;
    let mut cumulative = 0.0;
    let mut last_positive = None;
    for (&action, &probability) in lookup.actions.iter().zip(&lookup.probabilities) {
        if probability > 0.0 {
            last_positive = Some(action);
        }
        cumulative += probability;
        if draw < cumulative {
            return Ok(action);
        }
    }
    last_positive.ok_or(LookupError::Invalid("empty probability support"))
}

pub fn play_detached(
    blueprint: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    seed: u64,
) -> Result<DetachedHand, LookupError> {
    let context = HandContext::new("detached", deal(seed, 0))?;
    let mut state = PublicState::with_context(rules, &context)?;
    let mut stream = Stream::new(seed, 0, StreamDomain::Arena);
    let mut decisions = Vec::new();
    loop {
        match &state.snapshot().phase {
            Phase::Betting { actor } => {
                let query = VisibleQuery::from_hand(&state, &context)?;
                let lookup = blueprint.lookup(&query, rules, model)?;
                let action = sample_action(&lookup, &mut stream)?;
                state = apply(&state, *actor, action)?;
                decisions.push(lookup);
            }
            Phase::Chance { .. } => state = reveal_next(&state, &context)?,
            Phase::Showdown => state = settle(&state, &context)?,
            Phase::Terminal { settlement } => {
                if settlement
                    .final_stacks
                    .iter()
                    .map(|chips| chips.get())
                    .sum::<u64>()
                    != 60_000
                    || settlement.utilities.iter().sum::<i64>() != 0
                {
                    return Err(LookupError::Invalid("detached settlement accounting"));
                }
                return Ok(DetachedHand {
                    seed,
                    decisions,
                    history: state.snapshot().history.clone(),
                    settlement: settlement.as_ref().clone(),
                });
            }
        }
    }
}

/// Independent policy-free legal hands. Even hands always check/call; odd
/// hands check/call on three quarters of draws and sample the full menu on
/// the remaining quarter. Deals and actions use separate pinned streams.
pub fn generate_corpus(
    rules: &ValidatedRules,
    seed: u64,
    hands: u32,
) -> Result<Vec<VisibleQuery>, LookupError> {
    if hands == 0 || hands > 1024 {
        return Err(LookupError::Capacity);
    }
    let mut queries = Vec::new();
    for hand in 0..u64::from(hands) {
        let context = HandContext::new("coverage-corpus", deal(seed, hand))?;
        let mut state = PublicState::with_context(rules, &context)?;
        let mut stream = Stream::new(seed, hand, StreamDomain::Arena);
        loop {
            match &state.snapshot().phase {
                Phase::Betting { actor } => {
                    queries.push(VisibleQuery::from_hand(&state, &context)?);
                    let menu = MenuId::SmallV1.generate(&state, *actor)?;
                    let action = if hand.is_multiple_of(2) || !stream.next_u64().is_multiple_of(4) {
                        menu.actions()
                            .iter()
                            .copied()
                            .find(|action| matches!(action, Action::Call | Action::Check))
                            .unwrap_or(menu.actions()[0])
                    } else {
                        let bound = NonZeroU64::new(menu.actions().len() as u64)
                            .ok_or(LookupError::Invalid("empty action menu"))?;
                        menu.actions()[stream.bounded(bound) as usize]
                    };
                    state = apply(&state, *actor, action)?;
                }
                Phase::Chance { .. } => state = reveal_next(&state, &context)?,
                Phase::Showdown | Phase::Terminal { .. } => break,
            }
        }
    }
    Ok(queries)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CoverageCounts {
    pub attempts: usize,
    pub exact: usize,
    pub forced: usize,
    pub unseen_history: usize,
    pub unseen_bucket: usize,
    pub undefined_average: usize,
    pub off_tree: usize,
    pub invalid: usize,
    pub eligible: usize,
    pub coverage: Option<f64>,
}

impl CoverageCounts {
    pub fn record(&mut self, result: &Result<Lookup, LookupError>) {
        self.attempts += 1;
        match result {
            Ok(lookup) => match lookup.category {
                LookupCategory::Exact => self.exact += 1,
                LookupCategory::Forced => self.forced += 1,
                LookupCategory::UnseenHistory => self.unseen_history += 1,
                LookupCategory::UnseenBucket => self.unseen_bucket += 1,
                LookupCategory::UndefinedAverage => self.undefined_average += 1,
            },
            Err(LookupError::OffTree(_)) => self.off_tree += 1,
            Err(_) => self.invalid += 1,
        }
        self.eligible = self.exact + self.unseen_history + self.unseen_bucket;
        self.coverage = (self.eligible > 0).then(|| self.exact as f64 / self.eligible as f64);
    }
}

#[derive(Debug, Serialize)]
pub struct CoverageReport {
    pub total: CoverageCounts,
    /// Preflop through river, then BTN, SB, BB, UTG, HJ, CO.
    pub by_street_seat: [[CoverageCounts; 6]; 4],
    pub exact_probe_indices: Vec<usize>,
    pub exact_probe_keys: Vec<(usize, DecisionKey)>,
    pub invalid_probes: Vec<(usize, String)>,
}

pub fn report_coverage(
    blueprint: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    queries: &[VisibleQuery],
) -> Result<CoverageReport, LookupError> {
    blueprint.check_environment(rules, model)?;
    let mut report = CoverageReport {
        total: CoverageCounts::default(),
        by_street_seat: std::array::from_fn(|_| std::array::from_fn(|_| CoverageCounts::default())),
        exact_probe_indices: Vec::new(),
        exact_probe_keys: Vec::new(),
        invalid_probes: Vec::new(),
    };
    for (index, query) in queries.iter().enumerate() {
        let result = blueprint.lookup(query, rules, model);
        report.total.record(&result);
        report.by_street_seat[street_index(query.street)][query.actor.index()].record(&result);
        match result {
            Ok(lookup) if lookup.category == LookupCategory::Exact => {
                report.exact_probe_indices.push(index);
                if let Some(key) = lookup.key {
                    report.exact_probe_keys.push((index, key));
                }
            }
            Err(error @ LookupError::Blueprint(_)) => return Err(error),
            Err(error) if !matches!(error, LookupError::OffTree(_)) => {
                report.invalid_probes.push((index, error.to_string()))
            }
            _ => {}
        }
    }
    Ok(report)
}

#[derive(Debug, Serialize)]
pub struct Latency {
    pub queries: usize,
    pub elapsed_seconds: f64,
    pub queries_per_second: f64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
}

fn profile(
    count: usize,
    mut query: impl FnMut(usize) -> Result<(), LookupError>,
) -> Result<Latency, LookupError> {
    let mut samples = Vec::with_capacity(count);
    let start = Instant::now();
    for i in 0..count {
        let single = Instant::now();
        query(i)?;
        samples.push(single.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
    }
    let elapsed_seconds = start.elapsed().as_secs_f64();
    samples.sort_unstable();
    let percentile = |p: usize| samples[(count * p).div_ceil(100) - 1];
    Ok(Latency {
        queries: count,
        elapsed_seconds,
        queries_per_second: count as f64 / elapsed_seconds,
        p50_ns: percentile(50),
        p95_ns: percentile(95),
        p99_ns: percentile(99),
    })
}

#[derive(Debug, Serialize)]
pub struct BenchmarkReport {
    pub input_queries: usize,
    pub distinct_input_queries: usize,
    pub repeated_timed_queries: usize,
    pub distinct_keys: usize,
    pub warmup_queries: usize,
    pub full: Latency,
    pub indexed: Latency,
    pub maximum_query_scratch_bytes: usize,
}

pub fn benchmark(
    blueprint: &Blueprint,
    rules: &ValidatedRules,
    model: &VerifiedArtifact,
    queries: &[VisibleQuery],
    timed_queries: usize,
) -> Result<BenchmarkReport, LookupError> {
    if queries.is_empty() || timed_queries == 0 || timed_queries > 1_000_000 {
        return Err(LookupError::Capacity);
    }
    let mut warmup = Vec::with_capacity(queries.len());
    let mut keys = std::collections::BTreeSet::new();
    let mut inputs = std::collections::BTreeSet::new();
    let mut maximum_query_scratch_bytes = 0;
    for (index, query) in queries.iter().enumerate() {
        let lookup = blueprint.lookup(query, rules, model)?;
        if index < timed_queries {
            if let Some(key) = &lookup.key {
                keys.insert(key.clone());
            }
            let bytes = serde_json::to_vec(query)
                .map_err(|_| LookupError::Invalid("query serialization"))?;
            inputs.insert(*blake3::hash(&bytes).as_bytes());
        }
        maximum_query_scratch_bytes = maximum_query_scratch_bytes
            .max(blueprint.query_scratch_bytes(query.history.len(), model)?);
        warmup.push(lookup);
    }
    let full = profile(timed_queries, |i| {
        std::hint::black_box(blueprint.lookup(&queries[i % queries.len()], rules, model)?);
        Ok(())
    })?;
    let indexed = profile(timed_queries, |i| {
        let lookup = &warmup[i % warmup.len()];
        if let Some(key) = &lookup.key {
            std::hint::black_box(Blueprint::classify(blueprint.find(key)?, &lookup.actions)?);
        }
        Ok(())
    })?;
    Ok(BenchmarkReport {
        input_queries: queries.len(),
        distinct_input_queries: inputs.len(),
        repeated_timed_queries: timed_queries - inputs.len(),
        distinct_keys: keys.len(),
        warmup_queries: queries.len(),
        full,
        indexed,
        maximum_query_scratch_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forced_descriptor_and_undefined_coverage_denominator() {
        let actions = vec![Action::Check];
        let (category, key, probabilities) = forced(&actions).unwrap();
        assert_eq!(category, LookupCategory::Forced);
        assert!(key.is_none());
        assert_eq!(probabilities, [1.0]);
        assert!(forced(&[]).is_err());
        let mut counts = CoverageCounts::default();
        counts.record(&Ok(Lookup {
            category,
            key,
            actions,
            probabilities,
            street_policy_id: "fixture".into(),
            blueprint_digest: "fixture".into(),
        }));
        assert_eq!(counts.forced, 1);
        assert_eq!(counts.attempts, 1);
        assert_eq!(counts.eligible, 0);
        assert_eq!(counts.coverage, None);
    }
}
