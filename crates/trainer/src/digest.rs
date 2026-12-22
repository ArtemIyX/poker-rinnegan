//! Canonical little-endian logical state encoding for the micro reference.
use std::io::{self, Read, Write};

use rinnegan_game::Action;
use rinnegan_store::policy::{self, PolicyDecodeError};

impl From<PolicyDecodeError> for CodecError {
    fn from(error: PolicyDecodeError) -> Self {
        match error {
            PolicyDecodeError::Io(error) => Self::Io(error),
            PolicyDecodeError::Invalid(reason) | PolicyDecodeError::Incompatible(reason) => {
                Self::Invalid(reason)
            }
            PolicyDecodeError::Capacity => Self::Allocation,
            error => Self::Train(error.into()),
        }
    }
}

use crate::{
    DecisionKey, Row, RunCounters, RunIdentity, RunLimits, SerialRun, StreetCounters,
    micro_io::CodecError,
};

const DOMAIN: &[u8] = b"rinnegan-serial-micro-logical-v1\0";

pub(crate) fn write_u64(writer: &mut impl Write, value: u64) -> Result<(), CodecError> {
    writer.write_all(&value.to_le_bytes())?;
    Ok(())
}

pub(crate) fn read_array<const N: usize>(reader: &mut impl Read) -> Result<[u8; N], CodecError> {
    let mut buffer = [0; N];
    reader.read_exact(&mut buffer)?;
    Ok(buffer)
}

pub(crate) fn read_u64(reader: &mut impl Read) -> Result<u64, CodecError> {
    Ok(u64::from_le_bytes(read_array(reader)?))
}

pub(crate) fn read_usize(reader: &mut impl Read) -> Result<usize, CodecError> {
    usize::try_from(read_u64(reader)?).map_err(|_| CodecError::Invalid("count overflow"))
}

fn write_usize(writer: &mut impl Write, value: usize) -> Result<(), CodecError> {
    write_u64(
        writer,
        u64::try_from(value).map_err(|_| CodecError::Invalid("count overflow"))?,
    )
}

pub(crate) fn write_identity(
    writer: &mut impl Write,
    value: &RunIdentity,
) -> Result<(), CodecError> {
    Ok(policy::write_identity(writer, value)?)
}

pub(crate) fn read_identity(reader: &mut impl Read) -> Result<RunIdentity, CodecError> {
    Ok(policy::read_identity(reader)?)
}

pub(crate) fn write_limits(writer: &mut impl Write, limits: &RunLimits) -> Result<(), CodecError> {
    for bound in [
        limits.max_rows,
        limits.max_slots,
        limits.map_bytes,
        limits.scratch_bytes,
        limits.cache_bytes,
        limits.max_path,
    ] {
        write_usize(writer, bound)?;
    }
    write_u64(writer, limits.max_nodes)
}

pub(crate) fn read_limits(reader: &mut impl Read) -> Result<RunLimits, CodecError> {
    Ok(RunLimits {
        max_rows: read_usize(reader)?,
        max_slots: read_usize(reader)?,
        map_bytes: read_usize(reader)?,
        scratch_bytes: read_usize(reader)?,
        cache_bytes: read_usize(reader)?,
        max_path: read_usize(reader)?,
        max_nodes: read_u64(reader)?,
    })
}

pub(crate) fn write_key(writer: &mut impl Write, key: &DecisionKey) -> Result<(), CodecError> {
    Ok(policy::write_key(writer, key)?)
}

pub(crate) fn read_key(
    reader: &mut impl Read,
    limits: &RunLimits,
) -> Result<DecisionKey, CodecError> {
    read_key_with_buckets(reader, limits, [4; 3])
}

pub(crate) fn read_key_with_buckets(
    reader: &mut impl Read,
    limits: &RunLimits,
    buckets: [u16; 3],
) -> Result<DecisionKey, CodecError> {
    Ok(policy::read_key(reader, limits.max_path, buckets)?)
}

pub(crate) fn write_actions(writer: &mut impl Write, actions: &[Action]) -> Result<(), CodecError> {
    Ok(policy::write_actions(writer, actions)?)
}

pub(crate) fn read_actions(reader: &mut impl Read) -> Result<Vec<Action>, CodecError> {
    Ok(policy::read_actions(reader)?)
}

pub(crate) fn write_counters(
    writer: &mut impl Write,
    counters: &RunCounters,
) -> Result<(), CodecError> {
    for row in &counters.streets {
        for value in [
            row.target_visits,
            row.opponent_reads,
            row.opponent_misses,
            row.forced,
            row.assignments,
            row.action_slots,
            row.new_rows,
        ] {
            write_u64(writer, value)?;
        }
    }
    for value in [counters.terminals, counters.reveals, counters.showdowns] {
        write_u64(writer, value)?;
    }
    Ok(())
}

pub(crate) fn write_pruning_counters(
    writer: &mut impl Write,
    counters: &RunCounters,
) -> Result<(), CodecError> {
    for row in &counters.streets {
        let p = row.pruning;
        for value in [
            p.eligible,
            p.skipped,
            p.evaluated,
            p.full_evaluated,
            p.protected_unseen,
            p.protected_uniform,
            p.protected_river,
            p.protected_mass,
            p.protected_threshold,
            p.protected_terminal,
            p.protected_uncertain,
        ] {
            write_u64(writer, value)?;
        }
    }
    let p = counters.pruning_passes;
    for counts in [
        p.warmup,
        p.forced,
        p.random_only,
        p.selective,
        p.forced_random_overlap,
    ] {
        for value in counts {
            write_u64(writer, value)?;
        }
    }
    Ok(())
}

pub(crate) fn read_counters(reader: &mut impl Read) -> Result<RunCounters, CodecError> {
    let mut streets = [StreetCounters::default(); 4];
    for row in &mut streets {
        *row = StreetCounters {
            target_visits: read_u64(reader)?,
            opponent_reads: read_u64(reader)?,
            opponent_misses: read_u64(reader)?,
            forced: read_u64(reader)?,
            assignments: read_u64(reader)?,
            action_slots: read_u64(reader)?,
            new_rows: read_u64(reader)?,
            ..StreetCounters::default()
        };
    }
    Ok(RunCounters {
        streets,
        terminals: read_u64(reader)?,
        reveals: read_u64(reader)?,
        showdowns: read_u64(reader)?,
        ..RunCounters::default()
    })
}

pub(crate) fn write_payload(writer: &mut impl Write, run: &SerialRun) -> Result<(), CodecError> {
    write_identity(writer, &run.identity)?;
    write_limits(writer, &run.limits)?;
    write_u64(writer, run.next_pass)?;
    for count in run.seat_passes {
        write_u64(writer, count)?;
    }
    write_counters(writer, &run.counters)?;
    write_usize(writer, run.rows.len())?;
    for (key, Row { actions, regrets }) in &run.rows {
        write_key(writer, key)?;
        write_actions(writer, actions)?;
        for regret in regrets {
            write_u64(writer, regret.to_bits())?;
        }
    }
    Ok(())
}

/// Hash only canonical logical fields, never host paths, timing, file framing or caches.
pub fn logical_digest(run: &SerialRun) -> Result<String, CodecError> {
    run.validate_run()?;
    let mut writer = LogicalHasher::new();
    write_payload(&mut writer, run)?;
    Ok(writer.digest())
}

pub(crate) struct LogicalHasher(blake3::Hasher);

impl LogicalHasher {
    pub(crate) fn new() -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(DOMAIN);
        Self(hasher)
    }

    pub(crate) fn new_r1() -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"rinnegan-resident-r1-logical-v1\0");
        Self(hasher)
    }

    pub(crate) fn new_variant(contract: &str) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"rinnegan-resident-variant-logical-v1\0");
        hasher.update(&(contract.len() as u64).to_le_bytes());
        hasher.update(contract.as_bytes());
        Self(hasher)
    }

    pub(crate) fn new_semantic() -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"rinnegan-resident-semantic-v1\0");
        Self(hasher)
    }

    pub(crate) fn new_r1_integer(units_per_chip: u32, epoch_passes: u64) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"rinnegan-resident-r1-logical-i32-v1\0");
        hasher.update(&units_per_chip.to_le_bytes());
        hasher.update(&epoch_passes.to_le_bytes());
        Self(hasher)
    }

    pub(crate) fn new_r1_f32(epoch_passes: u64) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"rinnegan-resident-r1-logical-f32-v1\0");
        hasher.update(&epoch_passes.to_le_bytes());
        Self(hasher)
    }

    pub(crate) fn digest(&self) -> String {
        self.0.finalize().to_hex().to_string()
    }
}

impl Write for LogicalHasher {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
