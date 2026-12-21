//! Fixed logical scheduling with bounded queues and scoped immutable workers.
use rinnegan_abstraction::cache::AssignmentCache;
use serde::Serialize;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    TrainError,
    serial::RunCounters,
    worker::{self, Chunk, Inputs},
};

pub const R1_CONTRACT: &str = "resident-r1-v1/external-sampling/current-v1/f64-le/no-pruning/6-pass-chunk/96-pass-epoch/adjacent-pair-v1/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0";
pub const EPOCH_PASSES: u64 = 96;
pub const BENCHMARK_EPOCH_PASSES: u64 = 384;
pub const R1_BENCHMARK_CONTRACT: &str = "resident-r1-v1/external-sampling/current-v1/f64-le/no-pruning/6-pass-chunk/384-pass-epoch/adjacent-pair-v1/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0";

pub fn contract(epoch_passes: u64) -> Result<&'static str, TrainError> {
    match epoch_passes {
        EPOCH_PASSES => Ok(R1_CONTRACT),
        BENCHMARK_EPOCH_PASSES => Ok(R1_BENCHMARK_CONTRACT),
        _ => Err(TrainError::Invalid("unsupported R1 epoch width")),
    }
}

pub fn contract_for_format(
    epoch_passes: u64,
    format: rinnegan_store::RegretFormat,
) -> Result<&'static str, TrainError> {
    match format {
        rinnegan_store::RegretFormat::F64 => contract(epoch_passes),
        rinnegan_store::RegretFormat::I32 { .. } => match epoch_passes {
            EPOCH_PASSES => Ok(
                "resident-r1-v2/external-sampling/current-v1/i32-le/ties-even/epoch-sum-v1/no-pruning/6-pass-chunk/96-pass-epoch/adjacent-pair-v1/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0",
            ),
            BENCHMARK_EPOCH_PASSES => Ok(
                "resident-r1-v2/external-sampling/current-v1/i32-le/ties-even/epoch-sum-v1/no-pruning/6-pass-chunk/384-pass-epoch/adjacent-pair-v1/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0",
            ),
            _ => Err(TrainError::Invalid("unsupported R1 epoch width")),
        },
    }
}

pub fn logical_chunks(epoch_passes: u64) -> Result<usize, TrainError> {
    contract(epoch_passes)?;
    Ok(epoch_passes as usize / CHUNK_PASSES)
}
pub const CHUNK_PASSES: usize = 6;
pub const LOGICAL_CHUNKS: usize = EPOCH_PASSES as usize / CHUNK_PASSES;
pub const STACK_BYTES: usize = 2 << 20;
pub const TRAVERSAL_BYTES: usize = 8 << 20;
pub const CHUNK_BYTES: usize = 1 << 20;
const QUEUE_LIMIT: usize = 2;

#[derive(Clone, Copy, Debug, Default)]
pub enum Delivery {
    #[default]
    Ordered,
    Reversed,
    Delayed,
}

/// Explicit diagnostic fault injection; normal execution uses the defaults.
#[derive(Clone, Copy, Debug, Default)]
pub struct EpochOptions {
    pub delivery: Delivery,
    pub fail_chunk: Option<usize>,
    pub panic_chunk: Option<usize>,
    pub stale_chunk: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct EpochReport {
    pub first_pass: u64,
    pub next_pass: u64,
    pub counters: RunCounters,
    pub active_workers: usize,
    pub peak_scratch_bytes: usize,
    pub card_bytes: usize,
    pub max_queue_depth: usize,
    pub reduction_micros: u64,
    pub traversal_micros: u64,
    pub commit_micros: u64,
    pub reduction_only_micros: u64,
    pub prepare_micros: u64,
    pub atomic_commit_micros: u64,
    pub executor_init_micros: u64,
    pub worker_init_micros: u64,
    pub worker_traversal_micros: u64,
    pub queue_wait_micros: u64,
    pub worker_startups: usize,
    pub cache_allocations: usize,
    pub slowest_chunk_micros: u64,
    pub chunk_micros: Vec<u64>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub deal_cache_hits: u64,
    pub assignment_micros: u64,
    pub lookup_micros: u64,
    pub trace_digests: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub numeric_trace: Vec<rinnegan_store::AggregateTrace>,
    pub merge_bytes: usize,
    pub peak_active_workers: usize,
    pub completion_order: Vec<usize>,
    pub delivery_order: Vec<usize>,
}

/// Execution variants differ only in thread and assignment-cache lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerVariant {
    #[default]
    W0,
    W1,
    W2,
    W3,
}

/// Owns the bounded persistent executor. Thread and cache allocation happens
/// only after the resident coordinator has admitted their full reservations.
pub struct EpochExecutor {
    variant: WorkerVariant,
    active: usize,
    aggregate_cache_bytes: Option<usize>,
    pool: Option<rayon::ThreadPool>,
    pool_threads: Vec<thread::JoinHandle<()>>,
    caches: Vec<Option<AssignmentCache>>,
    allocated_budget: Option<usize>,
    cached_artifact: Option<[u8; 32]>,
    numeric_trace_limit: usize,
}

impl EpochExecutor {
    pub fn new(
        variant: WorkerVariant,
        active_workers: usize,
        aggregate_cache_bytes: Option<usize>,
    ) -> Result<Self, TrainError> {
        if active_workers == 0 || active_workers > BENCHMARK_EPOCH_PASSES as usize / CHUNK_PASSES {
            return Err(TrainError::Invalid("invalid R1 worker count"));
        }
        Ok(Self {
            variant,
            active: active_workers,
            aggregate_cache_bytes,
            pool: None,
            pool_threads: Vec::new(),
            caches: Vec::new(),
            allocated_budget: None,
            cached_artifact: None,
            numeric_trace_limit: 0,
        })
    }

    /// Limit per-epoch retained aggregate traces. Zero disables diagnostics.
    pub fn set_numeric_trace_limit(&mut self, bytes: usize) {
        self.numeric_trace_limit = bytes;
    }

    pub(crate) fn numeric_trace_limit(&self) -> usize {
        self.numeric_trace_limit
    }

    pub fn cache_bytes(&self, default_per_worker: usize) -> usize {
        self.aggregate_cache_bytes
            .map_or(default_per_worker, |budget| budget / self.active)
    }

    /// Idle stacks and caches remain charged to their usual ledger categories.
    pub fn retained_stack_bytes(&self) -> usize {
        self.pool_threads.len() * STACK_BYTES
    }

    pub fn retained_cache_bytes(&self) -> usize {
        self.caches
            .iter()
            .flatten()
            .map(|cache| cache.stats().bytes)
            .sum()
    }

    fn stop_pool(&mut self) {
        drop(self.pool.take());
        for handle in self.pool_threads.drain(..) {
            let _ = handle.join();
        }
    }

    pub(crate) fn validate_workers(&self, active: usize) -> Result<(), TrainError> {
        if self.active != active {
            return Err(TrainError::Invalid("executor worker count mismatch"));
        }
        Ok(())
    }
}

impl Drop for EpochExecutor {
    fn drop(&mut self) {
        self.stop_pool();
    }
}

fn micros(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

type Message = Result<Chunk, TrainError>;

#[derive(Default)]
struct QueueDepth {
    depth: usize,
    peak: usize,
}

#[derive(Default)]
struct QueueTelemetry {
    state: Mutex<QueueDepth>,
    ready: Condvar,
    wait_micros: AtomicU64,
}

impl QueueTelemetry {
    fn send(&self, sender: &SyncSender<Message>, mut message: Message) {
        let mut state = self.state.lock().expect("queue telemetry");
        loop {
            match sender.try_send(message) {
                Ok(()) => {
                    state.depth += 1;
                    state.peak = state.peak.max(state.depth);
                    self.ready.notify_all();
                    return;
                }
                Err(TrySendError::Disconnected(_)) => return,
                Err(TrySendError::Full(value)) => {
                    message = value;
                    let started = Instant::now();
                    state = self.ready.wait(state).expect("queue telemetry");
                    self.wait_micros
                        .fetch_add(micros(started), Ordering::Relaxed);
                }
            }
        }
    }

    fn recv(&self, receiver: &mpsc::Receiver<Message>) -> Option<Message> {
        let mut state = self.state.lock().expect("queue telemetry");
        loop {
            match receiver.try_recv() {
                Ok(value) => {
                    state.depth -= 1;
                    self.ready.notify_all();
                    return Some(value);
                }
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => {
                    // A worker can drop its final sender without queuing a value.
                    state = self
                        .ready
                        .wait_timeout(state, Duration::from_millis(1))
                        .expect("queue telemetry")
                        .0;
                }
            }
        }
    }

    fn peak(&self) -> usize {
        self.state.lock().expect("queue telemetry").peak
    }
}

pub(crate) struct DispatchResult {
    pub chunks: Vec<Chunk>,
    pub max_queue_depth: usize,
    pub peak_active_workers: usize,
    pub completion_order: Vec<usize>,
    pub delivery_order: Vec<usize>,
    pub executor_init_micros: u64,
    pub worker_init_micros: u64,
    pub queue_wait_micros: u64,
    pub worker_startups: usize,
    pub cache_allocations: usize,
}

#[derive(Default)]
struct DispatchState {
    cursor: AtomicUsize,
    cancel: AtomicBool,
    panicked: AtomicBool,
    live_workers: AtomicUsize,
    peak_active_workers: AtomicUsize,
    queue: QueueTelemetry,
    worker_init_micros: AtomicU64,
    cache_allocations: AtomicUsize,
}

impl DispatchState {
    fn run_worker(
        &self,
        inputs: Inputs<'_>,
        logical_chunks: usize,
        options: EpochOptions,
        tx: SyncSender<Message>,
        cache: &mut Option<AssignmentCache>,
        retain: bool,
    ) {
        let work = catch_unwind(AssertUnwindSafe(|| -> Result<(), TrainError> {
            let started = Instant::now();
            let cache = match cache {
                Some(cache) => {
                    cache.begin_epoch(retain);
                    cache
                }
                empty => {
                    *empty = Some(AssignmentCache::new(inputs.limits.cache_bytes)?);
                    self.cache_allocations.fetch_add(1, Ordering::Relaxed);
                    empty.as_mut().expect("initialized assignment cache")
                }
            };
            self.worker_init_micros
                .fetch_add(micros(started), Ordering::Relaxed);
            while !self.cancel.load(Ordering::Acquire) {
                let claimed = self.cursor.fetch_add(1, Ordering::Relaxed);
                if claimed >= logical_chunks {
                    break;
                }
                let id = match options.delivery {
                    Delivery::Reversed => logical_chunks - 1 - claimed,
                    _ => claimed,
                };
                if options.panic_chunk == Some(id) {
                    panic!("injected epoch worker panic");
                }
                let live = self.live_workers.fetch_add(1, Ordering::AcqRel) + 1;
                self.peak_active_workers.fetch_max(live, Ordering::AcqRel);
                let result = worker::run_chunk(inputs, id, cache, &self.cancel);
                self.live_workers.fetch_sub(1, Ordering::AcqRel);
                let mut chunk = result?;
                if options.fail_chunk == Some(id) {
                    return Err(TrainError::Invalid("injected epoch worker failure"));
                }
                if options.stale_chunk == Some(id) {
                    chunk.generation = chunk.generation.wrapping_add(1);
                }
                if matches!(options.delivery, Delivery::Delayed) && id % 2 == 0 {
                    thread::sleep(Duration::from_millis(2));
                }
                self.queue.send(&tx, Ok(chunk));
            }
            Ok(())
        }));
        let failure = match work {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            Err(_) => {
                self.panicked.store(true, Ordering::Release);
                Some(TrainError::Invalid("epoch worker panicked"))
            }
        };
        if let Some(error) = failure {
            self.cancel.store(true, Ordering::Release);
            self.queue.send(&tx, Err(error));
        }
    }

    fn drain(
        &self,
        receiver: &mpsc::Receiver<Message>,
        results: &mut Vec<Chunk>,
        completion_order: &mut Vec<usize>,
        error: &mut Option<TrainError>,
    ) {
        while let Some(message) = self.queue.recv(receiver) {
            match message {
                Ok(chunk) => {
                    completion_order.push(chunk.id);
                    if completion_order.len() == 1
                        && std::env::var("RINNEGAN_EPOCH_FAILPOINT").as_deref()
                            == Ok("after-first-result")
                    {
                        eprintln!("EPOCH_FAILPOINT after-first-result");
                        loop {
                            thread::park();
                        }
                    }
                    if error.is_none() {
                        results.push(chunk);
                    }
                }
                Err(worker_error) => {
                    self.cancel.store(true, Ordering::Release);
                    if error.is_none() {
                        *error = Some(worker_error);
                    }
                }
            }
        }
    }
}

impl EpochExecutor {
    pub(crate) fn dispatch(
        &mut self,
        inputs: Inputs<'_>,
        options: EpochOptions,
    ) -> Result<DispatchResult, TrainError> {
        let logical_chunks = logical_chunks(inputs.epoch_passes)?;
        if self.active > logical_chunks {
            return Err(TrainError::Invalid("invalid R1 worker count"));
        }
        let state = DispatchState::default();
        let (sender, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
        let mut results = Vec::new();
        results
            .try_reserve_exact(logical_chunks)
            .map_err(|_| TrainError::Limit("epoch chunk results"))?;
        let mut completion_order = Vec::with_capacity(logical_chunks);
        let mut error = None;
        let mut worker_startups = 0;
        let mut executor_init_micros = 0;
        if self.variant == WorkerVariant::W0 {
            thread::scope(|scope| {
                let started = Instant::now();
                let mut handles = Vec::new();
                for _ in 0..self.active {
                    let tx = sender.clone();
                    let state = &state;
                    let result = thread::Builder::new().stack_size(STACK_BYTES).spawn_scoped(
                        scope,
                        move || {
                            state.run_worker(inputs, logical_chunks, options, tx, &mut None, false);
                        },
                    );
                    match result {
                        Ok(handle) => {
                            worker_startups += 1;
                            handles.push(handle);
                        }
                        Err(spawn_error) => {
                            state.cancel.store(true, Ordering::Release);
                            error = Some(TrainError::Io(spawn_error));
                            break;
                        }
                    }
                }
                executor_init_micros = micros(started);
                drop(sender);
                state.drain(&receiver, &mut results, &mut completion_order, &mut error);
                for handle in handles {
                    if handle.join().is_err() && error.is_none() {
                        error = Some(TrainError::Invalid("epoch worker panicked"));
                    }
                }
            });
        } else {
            if self.pool.is_none() {
                let started = Instant::now();
                let pool_threads = &mut self.pool_threads;
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(self.active)
                    .stack_size(STACK_BYTES)
                    .spawn_handler(|worker_thread| {
                        let handle = thread::Builder::new()
                            .stack_size(STACK_BYTES)
                            .spawn(move || worker_thread.run())?;
                        pool_threads.push(handle);
                        Ok(())
                    })
                    .build();
                match pool {
                    Ok(pool) => self.pool = Some(pool),
                    Err(_) => {
                        self.stop_pool();
                        return Err(TrainError::Invalid("cannot initialize epoch executor"));
                    }
                }
                worker_startups = self.active;
                executor_init_micros = micros(started);
            }
            if self.allocated_budget != Some(inputs.limits.cache_bytes) {
                self.caches.clear();
                self.caches.resize_with(self.active, || None);
                self.allocated_budget = Some(inputs.limits.cache_bytes);
            }
            let artifact = inputs.model.identity();
            let retain =
                self.variant == WorkerVariant::W3 && self.cached_artifact == Some(artifact);
            self.cached_artifact = Some(artifact);
            // Keep the coordinating thread outside the pool so it can always
            // drain the bounded queue, including with a one-thread executor.
            self.pool
                .as_ref()
                .expect("initialized executor")
                .in_place_scope(|scope| {
                    for cache in &mut self.caches {
                        let tx = sender.clone();
                        let state = &state;
                        scope.spawn(move |_| {
                            state.run_worker(inputs, logical_chunks, options, tx, cache, retain);
                        });
                    }
                    drop(sender);
                    state.drain(&receiver, &mut results, &mut completion_order, &mut error);
                });
            let panicked = state.panicked.load(Ordering::Acquire);
            if panicked {
                // All scoped jobs are joined. A panic may have interrupted cache
                // mutation, so discard those tables and rebuild the pool on retry.
                self.stop_pool();
            }
            if panicked || self.variant == WorkerVariant::W1 {
                self.caches.iter_mut().for_each(|cache| *cache = None);
            }
        }
        if let Some(error) = error {
            return Err(error);
        }
        match options.delivery {
            Delivery::Ordered => results.sort_unstable_by_key(|chunk| chunk.id),
            Delivery::Reversed => results.sort_unstable_by_key(|chunk| std::cmp::Reverse(chunk.id)),
            Delivery::Delayed => {}
        }
        let delivery_order = results.iter().map(|chunk| chunk.id).collect();
        Ok(DispatchResult {
            chunks: results,
            max_queue_depth: state.queue.peak(),
            peak_active_workers: state.peak_active_workers.load(Ordering::Acquire),
            completion_order,
            delivery_order,
            executor_init_micros,
            worker_init_micros: state.worker_init_micros.load(Ordering::Relaxed),
            queue_wait_micros: state.queue.wait_micros.load(Ordering::Relaxed),
            worker_startups,
            cache_allocations: state.cache_allocations.load(Ordering::Relaxed),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_queue_releases_blocked_sender() {
        let queue = QueueTelemetry::default();
        let (sender, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
        for _ in 0..QUEUE_LIMIT {
            queue.send(&sender, Err(TrainError::Invalid("fixture")));
        }
        assert_eq!(queue.peak(), QUEUE_LIMIT);
        thread::scope(|scope| {
            let handle = scope.spawn(|| queue.send(&sender, Err(TrainError::Invalid("fixture"))));
            assert!(queue.recv(&receiver).unwrap().is_err());
            handle.join().unwrap();
        });
        drop(sender);
        for _ in 0..QUEUE_LIMIT {
            assert!(queue.recv(&receiver).unwrap().is_err());
        }
        assert!(queue.recv(&receiver).is_none());
        assert_eq!(queue.peak(), QUEUE_LIMIT);
    }
}
