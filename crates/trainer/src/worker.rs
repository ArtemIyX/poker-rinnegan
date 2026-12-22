//! One logical chunk, retaining raw visits under a compact local prefix dictionary.
use rinnegan_abstraction::{artifact::VerifiedArtifact, cache::AssignmentCache};
use rinnegan_game::{Action, ValidatedRules};
use rinnegan_store::{
    ActionToken, Edge, FrozenStoreView, ProbeStats, RegretFormat, RegretView, arena::MAX_WIDTH,
};
use std::{
    cell::Cell,
    mem::size_of,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(feature = "worker-software-profile")]
use crate::software_profile::{self, Allocation, Timer};

use crate::{
    DecisionKey, RunIdentity, RunLimits, TrainError, adapter,
    epoch::{CHUNK_BYTES, CHUNK_PASSES, TRAVERSAL_BYTES},
    map,
    pruning::{self, FullTraceCoverage, PruningEpoch, PruningExample, PruningReason},
    resident::{action_token, capacity, to_key},
    serial::{self, ChoiceTraceBuffer, FrozenRows, RunCounters},
};

struct Reader<'a> {
    view: FrozenStoreView<'a>,
    stats: Cell<ProbeStats>,
}

impl FrozenRows for Reader<'_> {
    fn regrets(
        &self,
        key: &DecisionKey,
        actions: &[Action],
    ) -> Result<Option<RegretView<'_>>, TrainError> {
        let key = to_key(key);
        let tokens: Vec<_> = actions.iter().copied().map(action_token).collect();
        #[cfg(feature = "worker-software-profile")]
        software_profile::growth::<ActionToken>(
            Allocation::ActionTokens,
            actions.len(),
            0,
            tokens.capacity(),
        );
        let mut stats = self.stats.get();
        let row = self.view.read_typed(&key, &tokens, &mut stats)?;
        self.stats.set(stats);
        Ok(row)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Prefix {
    pub parent: u32,
    pub edge: Edge,
}

pub(crate) struct Visit {
    pub pass: u64,
    pub ordinal: usize,
    pub prefix: u32,
    pub actor: u8,
    pub street: u8,
    pub bucket: u16,
    pub width: usize,
    pub mask: u8,
    pub actions: [ActionToken; MAX_WIDTH],
    pub deltas: [f64; MAX_WIDTH],
}

pub(crate) struct Chunk {
    pub generation: u64,
    pub id: usize,
    pub passes: [u64; CHUNK_PASSES],
    pub trace_digests: [[u8; 32]; CHUNK_PASSES],
    pub deal_digests: [Option<[u8; 32]>; CHUNK_PASSES],
    pub choice_trace: Option<Box<ChoiceTraceBuffer>>,
    pub prefixes: Vec<Prefix>,
    pub visits: Vec<Visit>,
    pub pruning_examples: Vec<PruningExample>,
    pub pruning_full_coverage: [Option<FullTraceCoverage>; CHUNK_PASSES],
    pub counters: RunCounters,
    pub targeted: Option<Box<crate::targeted::Telemetry>>,
    pub probes: ProbeStats,
    pub scratch: usize,
    pub cache: rinnegan_abstraction::cache::CacheStats,
    pub assignment_micros: u64,
    pub lookup_micros: u64,
    pub elapsed_micros: u64,
}

impl Chunk {
    fn new(generation: u64, id: usize) -> Self {
        Self {
            generation,
            id,
            passes: [u64::MAX; CHUNK_PASSES],
            trace_digests: [[0; 32]; CHUNK_PASSES],
            deal_digests: [None; CHUNK_PASSES],
            choice_trace: None,
            prefixes: Vec::new(),
            visits: Vec::new(),
            pruning_examples: Vec::new(),
            pruning_full_coverage: [None; CHUNK_PASSES],
            counters: RunCounters::default(),
            targeted: None,
            probes: ProbeStats::default(),
            scratch: 0,
            cache: Default::default(),
            assignment_micros: 0,
            lookup_micros: 0,
            elapsed_micros: 0,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.prefixes.capacity() * size_of::<Prefix>()
            + self.visits.capacity() * size_of::<Visit>()
            + self.pruning_examples.capacity() * size_of::<PruningExample>()
            + self
                .pruning_examples
                .iter()
                .map(|sample| sample.key.path.capacity() * size_of::<crate::PathEdge>())
                .sum::<usize>()
            + self.choice_trace.as_ref().map_or(0, |trace| trace.bytes())
            + self
                .targeted
                .as_ref()
                .map_or(0, |telemetry| telemetry.bytes())
    }

    fn prefix(&mut self, path: &[Edge]) -> Result<u32, TrainError> {
        let mut parent = 0;
        for &edge in path {
            let node = Prefix { parent, edge };
            parent = if let Some(index) = self.prefixes.iter().position(|p| *p == node) {
                (index + 1) as u32
            } else {
                if self.prefixes.len() == self.prefixes.capacity() {
                    capacity(
                        "chunk output",
                        self.bytes() + size_of::<Prefix>(),
                        CHUNK_BYTES,
                    )?;
                    #[cfg(feature = "worker-software-profile")]
                    let previous = self.prefixes.capacity();
                    self.prefixes
                        .try_reserve_exact(1)
                        .map_err(|_| TrainError::Limit("chunk prefixes"))?;
                    #[cfg(feature = "worker-software-profile")]
                    software_profile::growth::<Prefix>(
                        Allocation::ChunkPrefixes,
                        1,
                        previous,
                        self.prefixes.capacity(),
                    );
                    capacity("chunk output", self.bytes(), CHUNK_BYTES)?;
                }
                self.prefixes.push(node);
                self.prefixes.len() as u32
            };
        }
        Ok(parent)
    }

    fn push(&mut self, visit: Visit) -> Result<(), TrainError> {
        if self.visits.len() == self.visits.capacity() {
            capacity(
                "chunk output",
                self.bytes() + size_of::<Visit>(),
                CHUNK_BYTES,
            )?;
            #[cfg(feature = "worker-software-profile")]
            let previous = self.visits.capacity();
            self.visits
                .try_reserve_exact(1)
                .map_err(|_| TrainError::Limit("chunk visits"))?;
            #[cfg(feature = "worker-software-profile")]
            software_profile::growth::<Visit>(
                Allocation::ChunkVisits,
                1,
                previous,
                self.visits.capacity(),
            );
            capacity("chunk output", self.bytes(), CHUNK_BYTES)?;
        }
        self.visits.push(visit);
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Inputs<'a> {
    pub view: FrozenStoreView<'a>,
    pub regret_format: RegretFormat,
    pub choice_trace_limit: usize,
    pub identity: RunIdentity,
    pub limits: RunLimits,
    pub rules: &'a ValidatedRules,
    pub model: &'a VerifiedArtifact,
    pub generation: u64,
    pub first_pass: u64,
    pub epoch_passes: u64,
    pub buckets: [u16; 3],
    pub pruning: Option<PruningEpoch>,
    pub targeting: Option<&'a crate::targeted::Targeting>,
}

pub(crate) fn run_chunk(
    inputs: Inputs<'_>,
    id: usize,
    cache: &mut AssignmentCache,
    cancel: &AtomicBool,
) -> Result<Chunk, TrainError> {
    let started = std::time::Instant::now();
    if inputs.regret_format == RegretFormat::F32 {
        // The numerical environment is thread-local on supported CPUs.
        inputs.regret_format.validate()?;
    }
    let cache_before = cache.stats();
    let reader = Reader {
        view: inputs.view,
        stats: Cell::new(ProbeStats::default()),
    };
    let mut chunk = Chunk::new(inputs.generation, id);
    if let Some(targeting) = inputs.targeting {
        capacity(
            "targeted chunk output",
            chunk
                .bytes()
                .checked_add(crate::targeted::Telemetry::reserved_bytes(&targeting.trie))
                .ok_or(TrainError::Limit("targeted chunk output"))?,
            CHUNK_BYTES,
        )?;
        chunk.targeted = Some(Box::new(crate::targeted::Telemetry::new(&targeting.trie)?));
        capacity("targeted chunk output", chunk.bytes(), CHUNK_BYTES)?;
    }
    if inputs.choice_trace_limit != 0 {
        let limit = inputs
            .choice_trace_limit
            .min(CHUNK_BYTES.saturating_sub(chunk.bytes()));
        let mut trace = ChoiceTraceBuffer::new(limit);
        trace.set_limit(limit)?;
        chunk.choice_trace = Some(Box::new(trace));
    }
    let first = inputs.first_pass + (id * CHUNK_PASSES) as u64;
    let mut limits = inputs.limits;
    limits.scratch_bytes = limits.scratch_bytes.min(TRAVERSAL_BYTES);
    for offset in 0..CHUNK_PASSES {
        if cancel.load(Ordering::Acquire) {
            return Err(TrainError::Invalid("epoch cancelled"));
        }
        let pass = first + offset as u64;
        let chunk_bytes = chunk.bytes();
        if let Some(trace) = chunk.choice_trace.as_mut() {
            let other = chunk_bytes - trace.bytes();
            trace.set_limit(
                inputs
                    .choice_trace_limit
                    .min(CHUNK_BYTES.saturating_sub(other)),
            )?;
        }
        let pruning = if let Some(epoch) = &inputs.pruning {
            Some((epoch.config, epoch.decision(pass)?))
        } else {
            None
        };
        let collect_examples = pruning.is_some() && inputs.choice_trace_limit != 0;
        let draft = serial::walk_pass_with_pruning(
            &reader,
            inputs.identity,
            limits,
            pass,
            inputs.rules,
            inputs.model,
            cache,
            false,
            inputs.buckets,
            chunk.choice_trace.as_deref_mut(),
            pruning,
            collect_examples,
            inputs.targeting,
        )?;
        // Conversion replays one bounded path and one fixed action layout at a time.
        let scratch = draft
            .scratch_used
            .checked_add(limits.max_path * 64 + 4096)
            .ok_or(TrainError::Limit("worker scratch accounting"))?;
        capacity("traversal scratch", scratch, limits.scratch_bytes)?;
        chunk.scratch = chunk.scratch.max(scratch);
        chunk.counters = chunk.counters.checked_add(draft.counters)?;
        if let (Some(total), Some(pass)) = (&mut chunk.targeted, &draft.targeted) {
            total.merge(pass)?;
            capacity("targeted chunk output", chunk.bytes(), CHUNK_BYTES)?;
        }
        chunk.assignment_micros = chunk
            .assignment_micros
            .saturating_add(draft.assignment_micros);
        chunk.lookup_micros = chunk.lookup_micros.saturating_add(draft.lookup_micros);
        #[cfg(feature = "worker-software-profile")]
        let conversion_started = software_profile::start();
        let mut coverage = draft.pruning_full_coverage;
        if let Some(coverage) = &mut coverage {
            coverage.recorded = 0;
        }
        let mut full_records = chunk
            .pruning_examples
            .iter()
            .filter(|sample| sample.reason == PruningReason::FullPass)
            .count();
        for sample in draft.pruning_examples {
            let full = sample.reason == PruningReason::FullPass;
            if full {
                if full_records >= pruning::FULL_TRACE_ACTION_LIMIT {
                    continue;
                }
            } else if chunk
                .pruning_examples
                .iter()
                .filter(|prior| {
                    prior.reason != PruningReason::FullPass && prior.skipped == sample.skipped
                })
                .count()
                >= 2
            {
                continue;
            }
            let extra = size_of::<PruningExample>()
                + sample.key.path.capacity() * size_of::<crate::PathEdge>();
            // A diagnostic record can be censored rather than exceeding the
            // worker output grant. Coverage reports how much of each full pass
            // was actually retained, even if a chunk fills up.
            if chunk
                .bytes()
                .checked_add(extra)
                .ok_or(TrainError::Limit("pruning samples"))?
                > CHUNK_BYTES
            {
                continue;
            }
            chunk
                .pruning_examples
                .try_reserve_exact(1)
                .map_err(|_| TrainError::Limit("pruning samples"))?;
            chunk.pruning_examples.push(sample);
            capacity("chunk pruning samples", chunk.bytes(), CHUNK_BYTES)?;
            if full {
                full_records += 1;
                let coverage = coverage
                    .as_mut()
                    .ok_or(TrainError::Invalid("missing full pass coverage"))?;
                coverage.recorded = coverage
                    .recorded
                    .checked_add(1)
                    .ok_or(TrainError::Numeric("full trace records"))?;
            }
        }
        chunk.pruning_full_coverage[offset] = coverage;
        if pruning.is_some() && draft.masks.len() != draft.updates.len() {
            return Err(TrainError::Invalid("incomplete pruning masks"));
        }
        for (ordinal, update) in draft.updates.into_iter().enumerate() {
            adapter::validate_key_and_actions_with_buckets(
                &update.key,
                &update.actions,
                inputs.rules,
                inputs.buckets,
            )?;
            let key = to_key(&update.key);
            let prefix = chunk.prefix(&key.path)?;
            let width = update.actions.len();
            let mut actions = [ActionToken::default(); MAX_WIDTH];
            for (dest, action) in actions.iter_mut().zip(update.actions) {
                *dest = action_token(action);
            }
            let mut deltas = [0.0; MAX_WIDTH];
            deltas[..width].copy_from_slice(&update.deltas);
            chunk.push(Visit {
                pass,
                ordinal,
                prefix,
                actor: key.actor,
                street: map::street_index(update.key.street) as u8,
                bucket: key.bucket,
                width,
                mask: draft
                    .masks
                    .get(ordinal)
                    .copied()
                    .unwrap_or_else(|| pruning::full_mask(width)),
                actions,
                deltas,
            })?;
        }
        #[cfg(feature = "worker-software-profile")]
        software_profile::finish(conversion_started, Timer::ChunkConversion, 0);
        chunk.passes[offset] = pass;
        chunk.deal_digests[offset] = draft.deal_digest;
        chunk.trace_digests[offset] = *blake3::Hash::from_hex(&draft.trace_digest)
            .map_err(|_| TrainError::Invalid("epoch trace digest"))?
            .as_bytes();
    }
    chunk.probes = reader.stats.get();
    let cache_after = cache.stats();
    chunk.cache = rinnegan_abstraction::cache::CacheStats {
        hits: cache_after.hits - cache_before.hits,
        misses: if cache_after.bytes == 0 && !cache.deal_local_only() {
            chunk
                .counters
                .streets
                .iter()
                .map(|counter| counter.assignments)
                .sum()
        } else {
            cache_after.misses - cache_before.misses
        },
        evictions: cache_after.evictions - cache_before.evictions,
        deal_hits: cache_after.deal_hits - cache_before.deal_hits,
        bytes: cache_after.bytes,
        entries: cache_after.entries,
        recompute_misses: cache_after.recompute_misses - cache_before.recompute_misses,
        miss_compute_nanos: cache_after.miss_compute_nanos - cache_before.miss_compute_nanos,
        feature_nanos: cache_after.feature_nanos - cache_before.feature_nanos,
        center_nanos: cache_after.center_nanos - cache_before.center_nanos,
    };
    chunk.elapsed_micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    Ok(chunk)
}
