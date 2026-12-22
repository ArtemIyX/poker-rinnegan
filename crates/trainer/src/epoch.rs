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
        rinnegan_store::RegretFormat::DiscountedF64 if epoch_passes == EPOCH_PASSES => {
            Ok(crate::variant::R2_CONTRACT)
        }
        rinnegan_store::RegretFormat::DiscountedF64 => {
            Err(TrainError::Invalid("unsupported R2 epoch width"))
        }
        rinnegan_store::RegretFormat::F32 => match epoch_passes {
            EPOCH_PASSES => Ok(
                "resident-r1-v3/external-sampling/current-v1/f32-le/f32-epoch-add-v1/no-pruning/6-pass-chunk/96-pass-epoch/adjacent-pair-v1/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0",
            ),
            BENCHMARK_EPOCH_PASSES => Ok(
                "resident-r1-v3/external-sampling/current-v1/f32-le/f32-epoch-add-v1/no-pruning/6-pass-chunk/384-pass-epoch/adjacent-pair-v1/rinnegan-stream-v1/blake3-seed-le-pass-le-domain/chacha12-rand-chacha-0.9.0",
            ),
            _ => Err(TrainError::Invalid("unsupported R1 epoch width")),
        },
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
    pub cancel_chunk: Option<usize>,
    pub panic_chunk: Option<usize>,
    pub stale_chunk: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct EpochReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub targeted: Option<crate::targeted::Telemetry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pruning_examples: Vec<crate::pruning::PruningExample>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pruning_full_coverage: Vec<crate::pruning::FullTraceCoverage>,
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
    pub deal_digests: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub numeric_trace: Vec<rinnegan_store::AggregateTrace>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choice_trace: Vec<Vec<crate::serial::ChoiceTrace>>,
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
    choice_trace_limit: usize,
    placement: Option<Vec<usize>>,
    profile_workers: bool,
    deal_local_only: bool,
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
        let placement = match std::env::var("RINNEGAN_WORKER_CPUS") {
            Ok(raw) => Some(parse_placement(&raw, active_workers)?),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err(TrainError::Invalid("invalid worker CPU list")),
        };
        let profile_workers = std::env::var("RINNEGAN_WORKER_PROFILE").as_deref() == Ok("1");
        rinnegan_abstraction::features::selected_equity_kernel()
            .map_err(rinnegan_abstraction::artifact::ArtifactError::from)?;
        if (placement.is_some() || profile_workers) && variant != WorkerVariant::W2 {
            return Err(TrainError::Invalid(
                "worker placement and profiling require W2",
            ));
        }
        let deal_local_only = match std::env::var("RINNEGAN_WORKER_DEAL_LOCAL_ONLY") {
            Ok(raw) if raw == "1" => true,
            Ok(raw) if raw == "0" => false,
            Err(std::env::VarError::NotPresent) => false,
            _ => return Err(TrainError::Invalid("invalid deal-local-only flag")),
        };
        let mut executor = Self {
            variant,
            active: active_workers,
            aggregate_cache_bytes,
            pool: None,
            pool_threads: Vec::new(),
            caches: Vec::new(),
            allocated_budget: None,
            cached_artifact: None,
            numeric_trace_limit: 0,
            choice_trace_limit: 0,
            placement,
            profile_workers,
            deal_local_only: false,
        };
        if deal_local_only {
            executor.enable_deal_local_only()?;
        }
        Ok(executor)
    }

    /// Admit the explicit F3 deal-local-only experiment before the W2 pool
    /// is started. Ordinary zero-budget callers retain the uncached oracle.
    pub fn enable_deal_local_only(&mut self) -> Result<(), TrainError> {
        if self.variant != WorkerVariant::W2
            || self.aggregate_cache_bytes != Some(0)
            || self.pool.is_some()
            || self.allocated_budget.is_some()
        {
            return Err(TrainError::Invalid(
                "deal-local-only requires an unstarted W2 executor with zero aggregate cache bytes",
            ));
        }
        self.deal_local_only = true;
        Ok(())
    }

    /// Limit per-epoch retained aggregate traces. Zero disables diagnostics.
    pub fn set_numeric_trace_limit(&mut self, bytes: usize) {
        self.numeric_trace_limit = bytes;
    }

    pub(crate) fn numeric_trace_limit(&self) -> usize {
        self.numeric_trace_limit
    }

    /// Maximum additional retained choice trace bytes per epoch, including
    /// per-chunk records. Zero disables choice tracing.
    pub fn set_choice_trace_limit(&mut self, bytes: usize) {
        self.choice_trace_limit = bytes;
    }

    pub(crate) fn choice_trace_limit(&self) -> usize {
        self.choice_trace_limit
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

fn parse_placement(raw: &str, active: usize) -> Result<Vec<usize>, TrainError> {
    let mut cpus = Vec::with_capacity(active);
    for value in raw.split(',') {
        let cpu = value
            .parse::<usize>()
            .map_err(|_| TrainError::Invalid("invalid worker CPU list"))?;
        if cpus.len() == active || cpus.contains(&cpu) {
            return Err(TrainError::Invalid(
                "worker CPU list must contain distinct CPUs",
            ));
        }
        cpus.push(cpu);
    }
    if cpus.len() != active {
        return Err(TrainError::Invalid("worker CPU count mismatch"));
    }
    Ok(cpus)
}

fn log_thread_sample(stage: &str, id: u64) {
    match rinnegan_platform::sample() {
        Ok(sample) => eprintln!("{stage} {id} {} {}", sample.cpu, sample.cpu_nanos),
        Err(error) => eprintln!("WORKER_SAMPLE_UNAVAILABLE {stage} {error}"),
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
    profile: bool,
    deal_local_only: bool,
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
        let profile = self.profile;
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
            cache.set_profile(profile);
            cache.set_deal_local_only(self.deal_local_only)?;
            let init = micros(started);
            self.worker_init_micros.fetch_add(init, Ordering::Relaxed);
            if profile {
                eprintln!(
                    "WORKER_CACHE {} {} {} {}",
                    inputs.first_pass,
                    rayon::current_thread_index().unwrap_or(usize::MAX),
                    init,
                    cache.stats().bytes
                );
            }
            while !self.cancel.load(Ordering::Acquire) {
                let claimed = self.cursor.fetch_add(1, Ordering::Relaxed);
                if claimed >= logical_chunks {
                    break;
                }
                let id = match options.delivery {
                    Delivery::Reversed => logical_chunks - 1 - claimed,
                    _ => claimed,
                };
                if options.cancel_chunk == Some(id) {
                    self.cancel.store(true, Ordering::Release);
                    return Err(TrainError::Invalid("injected epoch cancellation"));
                }
                if options.panic_chunk == Some(id) {
                    panic!("injected epoch worker panic");
                }
                let live = self.live_workers.fetch_add(1, Ordering::AcqRel) + 1;
                self.peak_active_workers.fetch_max(live, Ordering::AcqRel);
                let before = profile.then(rinnegan_platform::sample);
                #[cfg(feature = "worker-software-profile")]
                let components = crate::software_profile::Scope::enter(profile);
                let result = worker::run_chunk(inputs, id, cache, &self.cancel);
                self.live_workers.fetch_sub(1, Ordering::AcqRel);
                let mut chunk = result?;
                if let Some(before) = before {
                    match (before, rinnegan_platform::sample()) {
                        (Ok(before), Ok(after)) => {
                            eprintln!(
                                "WORKER_CHUNK {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
                                inputs.first_pass,
                                id,
                                rayon::current_thread_index().unwrap_or(usize::MAX),
                                before.cpu,
                                after.cpu,
                                after.cpu_nanos.saturating_sub(before.cpu_nanos),
                                chunk.elapsed_micros,
                                chunk.assignment_micros,
                                chunk.lookup_micros,
                                chunk.scratch,
                                chunk.bytes(),
                                chunk.cache.bytes,
                                chunk.cache.hits,
                                chunk.cache.misses,
                                chunk.cache.deal_hits,
                                chunk.cache.evictions,
                                chunk.visits.len(),
                                chunk.cache.entries,
                                chunk.cache.recompute_misses,
                                chunk.cache.miss_compute_nanos,
                                chunk.cache.feature_nanos,
                                chunk.cache.center_nanos
                            );
                        }
                        (before, after) => {
                            eprintln!(
                                "WORKER_SAMPLE_UNAVAILABLE {} {}",
                                before
                                    .err()
                                    .map_or_else(String::new, |error| error.to_string()),
                                after
                                    .err()
                                    .map_or_else(String::new, |error| error.to_string())
                            );
                        }
                    }
                }
                #[cfg(feature = "worker-software-profile")]
                components.complete(
                    inputs.first_pass,
                    id,
                    rayon::current_thread_index().unwrap_or(usize::MAX),
                );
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
        let state = DispatchState {
            profile: self.profile_workers,
            deal_local_only: self.deal_local_only,
            ..DispatchState::default()
        };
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
                let placement = self.placement.as_deref();
                let profile = self.profile_workers;
                let receipt =
                    std::env::var("RINNEGAN_WORKER_PLACEMENT_RECEIPT").as_deref() == Ok("1");
                if receipt {
                    log_thread_sample("COORDINATOR_START", inputs.first_pass);
                }
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(self.active)
                    .stack_size(STACK_BYTES)
                    .spawn_handler(|worker_thread| {
                        let index = worker_thread.index();
                        let cpu = placement.map(|cpus| cpus[index]);
                        let handle = if let Some(cpu) = cpu {
                            let (ready, admitted) = mpsc::sync_channel(0);
                            let handle = thread::Builder::new().stack_size(STACK_BYTES).spawn(
                                move || match rinnegan_platform::pin_current(cpu) {
                                    Ok(guard) => {
                                        eprintln!("WORKER_PIN {index} {cpu}");
                                        if ready.send(Ok(())).is_ok() {
                                            worker_thread.run();
                                        }
                                        drop(guard);
                                    }
                                    Err(error) => {
                                        let _ = ready.send(Err(error));
                                    }
                                },
                            )?;
                            match admitted.recv() {
                                Ok(Ok(())) => handle,
                                result => {
                                    let _ = handle.join();
                                    return Err(match result {
                                        Ok(Err(error)) => error,
                                        _ => std::io::Error::other(
                                            "worker affinity acknowledgment lost",
                                        ),
                                    });
                                }
                            }
                        } else {
                            thread::Builder::new()
                                .stack_size(STACK_BYTES)
                                .spawn(move || {
                                    if profile || receipt {
                                        log_thread_sample("WORKER_START", index as u64);
                                    }
                                    worker_thread.run();
                                })?
                        };
                        pool_threads.push(handle);
                        Ok(())
                    })
                    .build();
                match pool {
                    Ok(pool) => self.pool = Some(pool),
                    Err(error) => {
                        if self.placement.is_some() {
                            eprintln!("WORKER_PLACEMENT_FAILED {error}");
                        }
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
            let profile = self.profile_workers;
            if profile {
                log_thread_sample("COORDINATOR_BEFORE", inputs.first_pass);
            }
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
            if profile {
                log_thread_sample("COORDINATOR_AFTER", inputs.first_pass);
            }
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
    fn placement_preserves_shuffled_cpu_ids_and_rejects_duplicates() {
        assert_eq!(parse_placement("7,2,11", 3).unwrap(), [7, 2, 11]);
        assert!(parse_placement("7,7,11", 3).is_err());
        assert!(parse_placement("7,2", 3).is_err());
        assert!(parse_placement("7,2,11,0", 3).is_err());
    }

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
