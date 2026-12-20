//! Fixed logical scheduling with bounded queues and scoped immutable workers.
use rinnegan_abstraction::cache::AssignmentCache;
use serde::Serialize;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::Duration,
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
    pub slowest_chunk_micros: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub deal_cache_hits: u64,
    pub assignment_micros: u64,
    pub lookup_micros: u64,
    pub trace_digests: Vec<String>,
    pub merge_bytes: usize,
    pub peak_active_workers: usize,
    pub completion_order: Vec<usize>,
    pub delivery_order: Vec<usize>,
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
                    state = self.ready.wait(state).expect("queue telemetry");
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
}

pub(crate) fn dispatch(
    inputs: Inputs<'_>,
    active: usize,
    options: EpochOptions,
) -> Result<DispatchResult, TrainError> {
    let logical_chunks = logical_chunks(inputs.epoch_passes)?;
    if active == 0 || active > logical_chunks {
        return Err(TrainError::Invalid("invalid R1 worker count"));
    }
    let cursor = AtomicUsize::new(0);
    let cancel = AtomicBool::new(false);
    let live_workers = AtomicUsize::new(0);
    let peak_active_workers = AtomicUsize::new(0);
    let queue = QueueTelemetry::default();
    let (sender, receiver) = mpsc::sync_channel(QUEUE_LIMIT);
    let mut results = Vec::new();
    results
        .try_reserve_exact(logical_chunks)
        .map_err(|_| TrainError::Limit("epoch chunk results"))?;
    thread::scope(|scope| {
        let mut handles = Vec::new();
        let mut error = None;
        for _ in 0..active {
            let tx = sender.clone();
            let cursor = &cursor;
            let cancel = &cancel;
            let queue = &queue;
            let live_workers = &live_workers;
            let peak_active_workers = &peak_active_workers;
            let result =
                thread::Builder::new()
                    .stack_size(STACK_BYTES)
                    .spawn_scoped(scope, move || {
                        let work = catch_unwind(AssertUnwindSafe(|| -> Result<(), TrainError> {
                            let mut cache = AssignmentCache::new(inputs.limits.cache_bytes)?;
                            while !cancel.load(Ordering::Acquire) {
                                let claimed = cursor.fetch_add(1, Ordering::Relaxed);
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
                                let live = live_workers.fetch_add(1, Ordering::AcqRel) + 1;
                                peak_active_workers.fetch_max(live, Ordering::AcqRel);
                                let result = worker::run_chunk(inputs, id, &mut cache, cancel);
                                live_workers.fetch_sub(1, Ordering::AcqRel);
                                let mut chunk = result?;
                                if options.fail_chunk == Some(id) {
                                    return Err(TrainError::Invalid(
                                        "injected epoch worker failure",
                                    ));
                                }
                                if options.stale_chunk == Some(id) {
                                    chunk.generation = chunk.generation.wrapping_add(1);
                                }
                                if matches!(options.delivery, Delivery::Delayed) && id % 2 == 0 {
                                    thread::sleep(Duration::from_millis(2));
                                }
                                queue.send(&tx, Ok(chunk));
                            }
                            Ok(())
                        }));
                        let failure = match work {
                            Ok(Ok(())) => None,
                            Ok(Err(error)) => Some(error),
                            Err(_) => Some(TrainError::Invalid("epoch worker panicked")),
                        };
                        if let Some(error) = failure {
                            cancel.store(true, Ordering::Release);
                            queue.send(&tx, Err(error));
                        }
                    });
            match result {
                Ok(handle) => handles.push(handle),
                Err(spawn_error) => {
                    cancel.store(true, Ordering::Release);
                    error = Some(TrainError::Io(spawn_error));
                    break;
                }
            }
        }
        drop(sender);
        let mut received = 0;
        let mut completion_order = Vec::with_capacity(logical_chunks);
        while let Some(message) = queue.recv(&receiver) {
            match message {
                Ok(chunk) => {
                    received += 1;
                    completion_order.push(chunk.id);
                    if received == 1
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
                    cancel.store(true, Ordering::Release);
                    if error.is_none() {
                        error = Some(worker_error);
                    }
                }
            }
        }
        for handle in handles {
            if handle.join().is_err() && error.is_none() {
                error = Some(TrainError::Invalid("epoch worker panicked"));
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
            max_queue_depth: queue.peak(),
            peak_active_workers: peak_active_workers.load(Ordering::Acquire),
            completion_order,
            delivery_order,
        })
    })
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
