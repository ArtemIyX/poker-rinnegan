//! Validate exact logical coverage, then remap local paths to ordered store inputs.
use std::mem::size_of;

use crate::{
    TrainError,
    epoch::{CHUNK_BYTES, CHUNK_PASSES, LOGICAL_CHUNKS},
    resident::capacity,
    serial::RunCounters,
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
}

pub(crate) fn remap(
    mut chunks: Vec<Chunk>,
    generation: u64,
    first_pass: u64,
    merge: usize,
    max_path: usize,
) -> Result<ReducedInputs, TrainError> {
    if chunks.len() != LOGICAL_CHUNKS {
        return Err(TrainError::Invalid("missing epoch chunks"));
    }
    chunks.sort_unstable_by_key(|chunk| chunk.id);
    let mut counters = RunCounters::default();
    let mut probes = ProbeStats::default();
    let mut scratch = 0;
    let mut bytes = chunks.capacity() * size_of::<Chunk>();
    let mut count = 0usize;
    let mut trace_digests = Vec::with_capacity(LOGICAL_CHUNKS * CHUNK_PASSES);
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
    // The store canonicalizes prefix IDs and orders exact keys while retaining
    // this input sequence as chunk/pass/event order for its fixed tree.
    Ok(ReducedInputs {
        updates,
        counters,
        probes,
        scratch,
        input_bytes: bytes,
        trace_digests,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::epoch::TRAVERSAL_BYTES;

    fn chunks() -> Vec<Chunk> {
        (0..LOGICAL_CHUNKS)
            .map(|id| Chunk {
                generation: 1,
                id,
                passes: std::array::from_fn(|offset| 96 + (id * CHUNK_PASSES + offset) as u64),
                trace_digests: [[0; 32]; CHUNK_PASSES],
                prefixes: Vec::new(),
                visits: Vec::new(),
                counters: RunCounters {
                    terminals: CHUNK_PASSES as u64,
                    ..RunCounters::default()
                },
                probes: ProbeStats::default(),
                scratch: TRAVERSAL_BYTES,
            })
            .collect()
    }

    fn accepts(chunks: Vec<Chunk>) -> bool {
        remap(chunks, 1, 96, 48 << 20, 244).is_ok()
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
