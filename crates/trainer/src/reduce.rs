//! Validate exact logical coverage, then remap local paths to ordered store inputs.
use std::mem::size_of;

use crate::{
    TrainError,
    epoch::{CHUNK_BYTES, CHUNK_PASSES, logical_chunks},
    pruning::{self, FullTraceCoverage, PruningExample, PruningReason},
    resident::capacity,
    serial::{ChoiceTrace, RunCounters},
    worker::Chunk,
};
use rinnegan_store::{Edge, LogicalKey, ProbeStats, Update, arena::MAX_WIDTH};

pub(crate) struct ReducedInputs {
    pub targeted: Option<crate::targeted::Telemetry>,
    pub updates: Vec<Update>,
    pub masks: Option<Vec<u8>>,
    pub pruning_examples: Vec<PruningExample>,
    pub pruning_full_coverage: Vec<FullTraceCoverage>,
    pub probes: ProbeStats,
    pub counters: RunCounters,
    pub scratch: usize,
    pub input_bytes: usize,
    pub trace_digests: Vec<String>,
    pub deal_digests: Vec<String>,
    pub choice_trace: Vec<Vec<ChoiceTrace>>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub deal_cache_hits: u64,
    pub assignment_micros: u64,
    pub lookup_micros: u64,
    pub slowest_chunk_micros: u64,
}

pub(crate) fn remap(
    mut chunks: Vec<Chunk>,
    generation: u64,
    first_pass: u64,
    merge: usize,
    max_path: usize,
    epoch_passes: u64,
) -> Result<ReducedInputs, TrainError> {
    let count_chunks = logical_chunks(epoch_passes)?;
    first_pass
        .checked_add(epoch_passes)
        .ok_or(TrainError::Numeric("epoch boundary"))?;
    if chunks.len() != count_chunks {
        return Err(TrainError::Invalid("missing epoch chunks"));
    }
    chunks.sort_unstable_by_key(|chunk| chunk.id);
    let mut counters = RunCounters::default();
    let mut probes = ProbeStats::default();
    let mut scratch = 0;
    let mut targeted: Option<crate::targeted::Telemetry> = None;
    let targeted_enabled = chunks[0].targeted.is_some();
    let mut cache_hits = 0u64;
    let mut cache_misses = 0u64;
    let mut cache_evictions = 0u64;
    let mut deal_cache_hits = 0u64;
    let mut assignment_micros = 0u64;
    let mut lookup_micros = 0u64;
    let mut slowest_chunk_micros = 0;
    let mut bytes = chunks.capacity() * size_of::<Chunk>();
    let mut count = 0usize;
    let pruning_enabled = !chunks[0].counters.pruning_passes.is_zero();
    let mut has_skips = false;
    let mut trace_digests = Vec::with_capacity(count_chunks * CHUNK_PASSES);
    bytes += trace_digests.capacity() * (size_of::<String>() + 64);
    let mut deal_digests = Vec::new();
    if targeted_enabled {
        let count = count_chunks * CHUNK_PASSES;
        bytes = bytes
            .checked_add(count * (size_of::<String>() + 64))
            .ok_or(TrainError::Limit("chance receipt memory"))?;
        capacity("chance receipt memory", bytes, merge)?;
        deal_digests
            .try_reserve_exact(count)
            .map_err(|_| TrainError::Limit("chance receipt allocation"))?;
    }
    for (id, chunk) in chunks.iter().enumerate() {
        if id != chunk.id || generation != chunk.generation {
            return Err(TrainError::Invalid("duplicate or stale epoch chunk"));
        }
        capacity("chunk output", chunk.bytes(), CHUNK_BYTES)?;
        for (offset, pass) in chunk.passes.iter().copied().enumerate() {
            if pass != first_pass + (id * CHUNK_PASSES + offset) as u64 {
                return Err(TrainError::Invalid("invalid epoch pass coverage"));
            }
        }
        trace_digests.extend(
            chunk
                .trace_digests
                .iter()
                .map(|bytes| blake3::Hash::from(*bytes).to_hex().to_string()),
        );
        for digest in chunk.deal_digests {
            match (targeted_enabled, digest) {
                (true, Some(hash)) => {
                    deal_digests.push(blake3::Hash::from(hash).to_hex().to_string())
                }
                (false, None) => {}
                _ => return Err(TrainError::Invalid("incomplete targeted deal receipt")),
            }
        }
        for (index, node) in chunk.prefixes.iter().enumerate() {
            if node.parent as usize > index {
                return Err(TrainError::Invalid("invalid local prefix dictionary"));
            }
        }
        capacity(
            "traversal scratch",
            chunk.scratch,
            crate::epoch::TRAVERSAL_BYTES,
        )?;
        let mut previous = None;
        let mut visits_by_street = [0u64; 4];
        let mut slots_by_street = [0u64; 4];
        let mut evaluated_by_street = [0u64; 4];
        if pruning_enabled != !chunk.counters.pruning_passes.is_zero() {
            return Err(TrainError::Invalid("inconsistent pruning chunk mode"));
        }
        chunk.counters.pruning_passes.validate([1; 6])?;
        for visit in &chunk.visits {
            if !chunk.passes.contains(&visit.pass)
                || visit.actor as u64 != visit.pass % 6
                || visit.street > 3
                || visit.prefix as usize > chunk.prefixes.len()
                || !(2..=MAX_WIDTH).contains(&visit.width)
                || visit.deltas[..visit.width].iter().any(|d| !d.is_finite())
                || visit.mask == 0
                || visit.mask & !pruning::full_mask(visit.width) != 0
                || (!pruning_enabled && visit.mask != pruning::full_mask(visit.width))
                || match previous {
                    None => visit.ordinal != 0,
                    Some((pass, ordinal)) if visit.pass == pass => visit.ordinal != ordinal + 1,
                    Some((pass, _)) => visit.pass <= pass || visit.ordinal != 0,
                }
            {
                return Err(TrainError::Invalid("invalid epoch visit ordering"));
            }
            previous = Some((visit.pass, visit.ordinal));
            visits_by_street[visit.street as usize] += 1;
            slots_by_street[visit.street as usize] += visit.width as u64;
            evaluated_by_street[visit.street as usize] += u64::from(visit.mask.count_ones());
            has_skips |= visit.mask != pruning::full_mask(visit.width);
        }
        for (street, counter) in chunk.counters.streets.iter().enumerate() {
            counter.pruning.validate(
                counter.action_slots,
                counter.target_visits,
                pruning_enabled,
            )?;
            if (pruning_enabled && counter.pruning.evaluated != evaluated_by_street[street])
                || counter.target_visits != visits_by_street[street]
                || counter.action_slots != slots_by_street[street]
                || counter.new_rows != 0
                || counter.opponent_misses > counter.opponent_reads
                || counter.target_visits.checked_add(counter.opponent_reads)
                    != Some(counter.assignments)
            {
                return Err(TrainError::Invalid("invalid epoch chunk counters"));
            }
        }
        if chunk.choice_trace.is_some() && pruning_enabled {
            let mut covered = 0u64;
            for (offset, full) in chunk.pruning_full_coverage.iter().enumerate() {
                let pass = chunk.passes[offset];
                let seat = (pass % 6) as usize;
                let schedule = chunk.counters.pruning_passes;
                let full_pass =
                    schedule.warmup[seat] + schedule.forced[seat] + schedule.random_only[seat] == 1;
                if full.is_some() != full_pass {
                    return Err(TrainError::Invalid("missing full pass trace receipt"));
                }
                let records = chunk
                    .pruning_examples
                    .iter()
                    .filter(|sample| {
                        sample.pass == pass && sample.reason == PruningReason::FullPass
                    })
                    .count() as u64;
                if let Some(full) = full {
                    if full.pass != pass || full.recorded != records || records > full.evaluated {
                        return Err(TrainError::Invalid("invalid full pruning trace coverage"));
                    }
                    covered = covered
                        .checked_add(full.evaluated)
                        .ok_or(TrainError::Numeric("full trace coverage"))?;
                } else if records != 0 {
                    return Err(TrainError::Invalid("unbound full pruning trace records"));
                }
            }
            let expected = chunk
                .counters
                .streets
                .iter()
                .map(|street| street.pruning.full_evaluated)
                .sum::<u64>();
            if covered != expected {
                return Err(TrainError::Invalid("missing full pruning trace coverage"));
            }
        }
        if let Some(trace) = &chunk.choice_trace {
            let count = chunk
                .counters
                .streets
                .iter()
                .try_fold(0u64, |sum, street| {
                    sum.checked_add(street.opponent_reads)
                        .ok_or(TrainError::Numeric("choice trace count"))
                })?;
            if trace.records.len() as u64 != count {
                return Err(TrainError::Invalid("incomplete choice trace"));
            }
            let mut last = None;
            for record in &trace.records {
                let expected_event = last
                    .filter(|(pass, _)| *pass == record.pass)
                    .map_or(0, |(_, event)| event + 1);
                if !chunk.passes.contains(&record.pass)
                    || last.is_some_and(|(pass, _)| record.pass < pass)
                    || record.event != expected_event
                    || record.selected >= record.actions.len()
                {
                    return Err(TrainError::Invalid("choice trace order or action"));
                }
                last = Some((record.pass, record.event));
            }
        }
        let leaves = evaluated_by_street.iter().sum::<u64>() - visits_by_street.iter().sum::<u64>()
            + CHUNK_PASSES as u64;
        if chunk.counters.terminals != leaves
            || chunk.counters.showdowns > leaves
            || chunk.counters.reveals > leaves * 3
        {
            return Err(TrainError::Invalid("invalid epoch chunk terminal counts"));
        }
        count = count
            .checked_add(chunk.visits.len())
            .ok_or(TrainError::Limit("epoch visit count"))?;
        bytes = bytes
            .checked_add(chunk.bytes())
            .ok_or(TrainError::Limit("epoch remap accounting"))?;
        if chunk.targeted.is_some() != targeted_enabled {
            return Err(TrainError::Invalid("inconsistent targeted telemetry mode"));
        }
        if let Some(telemetry) = &chunk.targeted {
            if let Some(total) = &mut targeted {
                total.merge(telemetry)?;
            } else {
                bytes = bytes
                    .checked_add(telemetry.bytes())
                    .ok_or(TrainError::Limit("targeted reduction memory"))?;
                capacity("targeted reduction memory", bytes, merge)?;
                targeted = Some((**telemetry).clone());
            }
        }
        counters = counters.checked_add(chunk.counters)?;
        probes = probes.checked_add(chunk.probes)?;
        scratch = scratch.max(chunk.scratch);
        for (total, increment) in [
            (&mut cache_hits, chunk.cache.hits),
            (&mut cache_misses, chunk.cache.misses),
            (&mut cache_evictions, chunk.cache.evictions),
            (&mut deal_cache_hits, chunk.cache.deal_hits),
        ] {
            *total = total
                .checked_add(increment)
                .ok_or(TrainError::Numeric("cache counter"))?;
        }
        assignment_micros = assignment_micros.saturating_add(chunk.assignment_micros);
        lookup_micros = lookup_micros.saturating_add(chunk.lookup_micros);
        slowest_chunk_micros = slowest_chunk_micros.max(chunk.elapsed_micros);
    }
    // Reserve all update headers once; path/action/delta vectors are charged per
    // visit with the simultaneously retained compact chunks still in scope.
    let mut updates = Vec::new();
    let headers = count
        .checked_mul(size_of::<Update>())
        .ok_or(TrainError::Limit("epoch remap accounting"))?;
    bytes = bytes
        .checked_add(headers)
        .ok_or(TrainError::Limit("epoch remap accounting"))?;
    capacity("epoch remap", bytes, merge)?;
    updates
        .try_reserve_exact(count)
        .map_err(|_| TrainError::Limit("epoch remap allocation"))?;
    let mut masks = if has_skips {
        bytes = bytes
            .checked_add(count)
            .ok_or(TrainError::Limit("pruning masks accounting"))?;
        capacity("epoch remap", bytes, merge)?;
        let mut masks = Vec::new();
        masks
            .try_reserve_exact(count)
            .map_err(|_| TrainError::Limit("pruning masks allocation"))?;
        if masks.capacity() > count {
            bytes = bytes
                .checked_add(masks.capacity() - count)
                .ok_or(TrainError::Limit("pruning masks accounting"))?;
        }
        capacity("epoch remap", bytes, merge)?;
        Some(masks)
    } else {
        None
    };
    for chunk in &chunks {
        for visit in &chunk.visits {
            let mut depth = 0;
            let mut prefix = visit.prefix;
            while prefix != 0 {
                depth += 1;
                prefix = chunk.prefixes[prefix as usize - 1].parent;
                if depth > max_path {
                    return Err(TrainError::Invalid("epoch local path depth"));
                }
            }
            let charge = depth * size_of::<Edge>()
                + visit.width * (size_of::<rinnegan_store::ActionToken>() + size_of::<f64>());
            bytes = bytes
                .checked_add(charge)
                .ok_or(TrainError::Limit("epoch remap accounting"))?;
            capacity("epoch remap", bytes, merge)?;
            let mut path = Vec::new();
            path.try_reserve_exact(depth)
                .map_err(|_| TrainError::Limit("epoch remap path"))?;
            let mut prefix = visit.prefix;
            while prefix != 0 {
                let node = chunk.prefixes[prefix as usize - 1];
                path.push(node.edge);
                prefix = node.parent;
            }
            path.reverse();
            if let Some(masks) = &mut masks {
                masks.push(visit.mask);
            }
            updates.push(Update {
                key: LogicalKey {
                    path,
                    actor: visit.actor,
                    street: visit.street,
                    bucket: visit.bucket,
                },
                actions: visit.actions[..visit.width].to_vec(),
                deltas: visit.deltas[..visit.width].to_vec(),
            });
        }
    }
    // Retain already admitted choice buffers in canonical chunk order without
    // flattening or copying their allocation. Charge the outer vector too.
    let mut choice_trace = Vec::new();
    if chunks.iter().any(|chunk| chunk.choice_trace.is_some()) {
        let extra = chunks
            .len()
            .checked_mul(size_of::<Vec<ChoiceTrace>>())
            .ok_or(TrainError::Limit("choice trace epoch accounting"))?;
        bytes = bytes
            .checked_add(extra)
            .ok_or(TrainError::Limit("choice trace epoch accounting"))?;
        capacity("epoch remap", bytes, merge)?;
        choice_trace
            .try_reserve_exact(chunks.len())
            .map_err(|_| TrainError::Limit("choice trace epoch allocation"))?;
        let actual = choice_trace
            .capacity()
            .checked_mul(size_of::<Vec<ChoiceTrace>>())
            .ok_or(TrainError::Limit("choice trace epoch accounting"))?;
        bytes = bytes
            .checked_add(actual - extra)
            .ok_or(TrainError::Limit("choice trace epoch accounting"))?;
        capacity("epoch remap", bytes, merge)?;
        for chunk in &mut chunks {
            choice_trace.push(
                chunk
                    .choice_trace
                    .take()
                    .ok_or(TrainError::Invalid("inconsistent choice trace"))?
                    .records,
            );
        }
    }
    // The store canonicalizes prefix IDs and orders exact keys while retaining
    // this input sequence as chunk/pass/event order for its fixed tree.
    let sample_count = chunks.iter().try_fold(0usize, |total, chunk| {
        total
            .checked_add(chunk.pruning_examples.len())
            .ok_or(TrainError::Limit("pruning samples count"))
    })?;
    let mut pruning_examples = Vec::new();
    if sample_count != 0 {
        let extra = sample_count
            .checked_mul(size_of::<PruningExample>())
            .ok_or(TrainError::Limit("pruning samples accounting"))?;
        bytes = bytes
            .checked_add(extra)
            .ok_or(TrainError::Limit("pruning samples accounting"))?;
        capacity("epoch remap", bytes, merge)?;
        pruning_examples
            .try_reserve_exact(sample_count)
            .map_err(|_| TrainError::Limit("pruning samples allocation"))?;
        let actual = pruning_examples
            .capacity()
            .checked_mul(size_of::<PruningExample>())
            .ok_or(TrainError::Limit("pruning samples accounting"))?;
        bytes = bytes
            .checked_add(actual - extra)
            .ok_or(TrainError::Limit("pruning samples accounting"))?;
        capacity("epoch remap", bytes, merge)?;
        for chunk in &mut chunks {
            pruning_examples.append(&mut chunk.pruning_examples);
        }
    }
    let coverage_count = chunks
        .iter()
        .map(|chunk| chunk.pruning_full_coverage.iter().flatten().count())
        .sum::<usize>();
    let mut pruning_full_coverage = Vec::new();
    if coverage_count > 0 {
        let extra = coverage_count
            .checked_mul(size_of::<FullTraceCoverage>())
            .ok_or(TrainError::Limit("full trace coverage accounting"))?;
        bytes = bytes
            .checked_add(extra)
            .ok_or(TrainError::Limit("full trace coverage accounting"))?;
        capacity("epoch remap", bytes, merge)?;
        pruning_full_coverage
            .try_reserve_exact(coverage_count)
            .map_err(|_| TrainError::Limit("full trace coverage allocation"))?;
        bytes = bytes
            .checked_add(pruning_full_coverage.capacity() * size_of::<FullTraceCoverage>() - extra)
            .ok_or(TrainError::Limit("full trace coverage accounting"))?;
        capacity("epoch remap", bytes, merge)?;
        pruning_full_coverage.extend(
            chunks
                .iter()
                .flat_map(|chunk| chunk.pruning_full_coverage.iter().flatten().copied()),
        );
    }
    Ok(ReducedInputs {
        targeted,
        updates,
        masks,
        pruning_examples,
        pruning_full_coverage,
        counters,
        probes,
        scratch,
        input_bytes: bytes,
        trace_digests,
        deal_digests,
        choice_trace,
        cache_hits,
        cache_misses,
        cache_evictions,
        deal_cache_hits,
        assignment_micros,
        lookup_micros,
        slowest_chunk_micros,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::epoch::{LOGICAL_CHUNKS, TRAVERSAL_BYTES};

    fn chunks() -> Vec<Chunk> {
        (0..LOGICAL_CHUNKS)
            .map(|id| Chunk {
                generation: 1,
                id,
                passes: std::array::from_fn(|offset| 96 + (id * CHUNK_PASSES + offset) as u64),
                trace_digests: [[0; 32]; CHUNK_PASSES],
                deal_digests: [None; CHUNK_PASSES],
                choice_trace: None,
                targeted: None,
                prefixes: Vec::new(),
                visits: Vec::new(),
                pruning_examples: Vec::new(),
                pruning_full_coverage: [None; CHUNK_PASSES],
                counters: RunCounters {
                    terminals: CHUNK_PASSES as u64,
                    ..RunCounters::default()
                },
                probes: ProbeStats::default(),
                scratch: TRAVERSAL_BYTES,
                cache: Default::default(),
                assignment_micros: 0,
                lookup_micros: 0,
                elapsed_micros: 0,
            })
            .collect()
    }

    fn accepts(chunks: Vec<Chunk>) -> bool {
        remap(chunks, 1, 96, 48 << 20, 244, 96).is_ok()
    }

    fn selective_chunks() -> Vec<Chunk> {
        let mut chunks = chunks();
        for chunk in &mut chunks {
            chunk.counters.pruning_passes.selective = [1; 6];
        }
        let chunk = &mut chunks[0];
        let street = &mut chunk.counters.streets[0];
        street.target_visits = 1;
        street.assignments = 1;
        street.action_slots = 2;
        street.pruning.eligible = 1;
        street.pruning.skipped = 1;
        street.pruning.evaluated = 1;
        street.pruning.protected_mass = 1;
        chunk.visits.push(crate::worker::Visit {
            pass: 96,
            ordinal: 0,
            prefix: 0,
            actor: 0,
            street: 0,
            bucket: 0,
            width: 2,
            mask: 1,
            actions: [rinnegan_store::ActionToken::default(); MAX_WIDTH],
            deltas: [0.0; MAX_WIDTH],
        });
        chunks
    }

    #[test]
    fn masked_remap_counts_only_evaluated_leaves() {
        let reduced = remap(selective_chunks(), 1, 96, 48 << 20, 244, 96).unwrap();
        assert_eq!(reduced.masks, Some(vec![1]));
        assert_eq!(reduced.counters.terminals, 96);
        assert_eq!(reduced.counters.streets[0].action_slots, 2);
        let mut corrupt = selective_chunks();
        corrupt[0].visits[0].mask = 3;
        assert!(!accepts(corrupt));
    }

    #[test]
    fn full_pass_coverage_accepts_censoring_and_rejects_missing_receipts() {
        let fixture = |coverage: Option<FullTraceCoverage>| {
            let mut chunks = selective_chunks();
            for chunk in &mut chunks {
                chunk.choice_trace = Some(Box::new(crate::serial::ChoiceTraceBuffer::new(1024)));
            }
            let chunk = &mut chunks[0];
            chunk.counters.pruning_passes.selective[0] = 0;
            chunk.counters.pruning_passes.forced[0] = 1;
            chunk.counters.streets[0].pruning = pruning::PruningCounts {
                evaluated: 2,
                full_evaluated: 2,
                ..Default::default()
            };
            chunk.counters.terminals += 1;
            chunk.visits[0].mask = 3;
            chunk.pruning_full_coverage[0] = coverage;
            chunks
        };
        assert!(!accepts(fixture(None)));
        let coverage = FullTraceCoverage {
            pass: 96,
            evaluated: 2,
            recorded: 0,
        };
        let result = remap(fixture(Some(coverage)), 1, 96, 48 << 20, 244, 96).unwrap();
        assert_eq!(result.pruning_full_coverage[0].recorded, 0);
        assert_eq!(result.pruning_full_coverage[0].evaluated, 2);
        assert!(result.masks.is_none());
    }

    #[test]
    fn result_coverage_refuses_malformed_chunks() {
        assert!(accepts(chunks()));
        let mut missing = chunks();
        missing.pop();
        assert!(!accepts(missing));
        let mut duplicate = chunks();
        duplicate[15].id = 0;
        assert!(!accepts(duplicate));
        let mut overlap = chunks();
        overlap[15].passes[0] = overlap[14].passes[0];
        assert!(!accepts(overlap));
        let mut stale = chunks();
        stale[15].generation = 0;
        assert!(!accepts(stale));
        let mut invalid_counter = chunks();
        invalid_counter[15].counters.terminals = 0;
        assert!(!accepts(invalid_counter));
        let mut excessive_scratch = chunks();
        excessive_scratch[15].scratch += 1;
        assert!(!accepts(excessive_scratch));
    }
}
