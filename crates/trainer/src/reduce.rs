//! Validate exact logical coverage, then remap local paths to ordered store inputs.
use std::mem::size_of;

use crate::{
    TrainError,
    epoch::{CHUNK_BYTES, CHUNK_PASSES, logical_chunks},
    resident::capacity,
    serial::{ChoiceTrace, RunCounters},
    worker::Chunk,
};
use rinnegan_store::{Edge, LogicalKey, ProbeStats, Update, arena::MAX_WIDTH};

pub(crate) struct ReducedInputs {
    pub updates: Vec<Update>,
    pub probes: ProbeStats,
    pub counters: RunCounters,
    pub scratch: usize,
    pub input_bytes: usize,
    pub trace_digests: Vec<String>,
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
    let mut cache_hits = 0u64;
    let mut cache_misses = 0u64;
    let mut cache_evictions = 0u64;
    let mut deal_cache_hits = 0u64;
    let mut assignment_micros = 0u64;
    let mut lookup_micros = 0u64;
    let mut slowest_chunk_micros = 0;
    let mut bytes = chunks.capacity() * size_of::<Chunk>();
    let mut count = 0usize;
    let mut trace_digests = Vec::with_capacity(count_chunks * CHUNK_PASSES);
    bytes += trace_digests.capacity() * (size_of::<String>() + 64);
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
        for visit in &chunk.visits {
            if !chunk.passes.contains(&visit.pass)
                || visit.actor as u64 != visit.pass % 6
                || visit.street > 3
                || visit.prefix as usize > chunk.prefixes.len()
                || !(2..=MAX_WIDTH).contains(&visit.width)
                || visit.deltas[..visit.width].iter().any(|d| !d.is_finite())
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
        }
        for (street, counter) in chunk.counters.streets.iter().enumerate() {
            if counter.target_visits != visits_by_street[street]
                || counter.action_slots != slots_by_street[street]
                || counter.new_rows != 0
                || counter.opponent_misses > counter.opponent_reads
                || counter.target_visits.checked_add(counter.opponent_reads)
                    != Some(counter.assignments)
            {
                return Err(TrainError::Invalid("invalid epoch chunk counters"));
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
        let leaves = slots_by_street.iter().sum::<u64>() - visits_by_street.iter().sum::<u64>()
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
    Ok(ReducedInputs {
        updates,
        counters,
        probes,
        scratch,
        input_bytes: bytes,
        trace_digests,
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
                choice_trace: None,
                prefixes: Vec::new(),
                visits: Vec::new(),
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
