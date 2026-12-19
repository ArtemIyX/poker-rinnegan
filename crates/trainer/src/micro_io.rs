//! Bounded, micro-only immutable checkpoint generations.
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use serde::Serialize;
use thiserror::Error;

use crate::{
    DecisionKey, Row, RunIdentity, RunLimits, SerialRun, TrainError,
    digest::{self, LogicalHasher},
};

const MAGIC: [u8; 8] = *b"RINM7CHK";
const HEADER_BYTES: u64 = 64;
const HASH_BYTES: u64 = 32;
const FIXED_PAYLOAD_BYTES: u64 = 512;
const KIND: u16 = 1;

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("micro checkpoint I/O: {0}")]
    Io(#[from] io::Error),
    #[error("invalid micro checkpoint: {0}")]
    Invalid(&'static str),
    #[error("micro checkpoint allocation failed")]
    Allocation,
    #[error(transparent)]
    Train(#[from] TrainError),
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckpointReceipt {
    pub path: PathBuf,
    pub next_pass: u64,
    pub logical_digest: String,
    /// BLAKE3 of header and payload; this digest is also the file's final 32 bytes.
    pub file_checksum: String,
    pub rows: u64,
}

fn generation_name(next_pass: u64) -> String {
    format!("gen-{next_pass:06}.bin")
}

fn checkpoint_path(path: &Path) -> Result<PathBuf, CodecError> {
    if path.is_dir() {
        let pointer = path.join("CURRENT");
        if !fs::symlink_metadata(&pointer)?.file_type().is_file() {
            return Err(CodecError::Invalid("CURRENT must be a regular file"));
        }
        let mut bytes = Vec::new();
        File::open(pointer)?.take(65).read_to_end(&mut bytes)?;
        let name =
            std::str::from_utf8(&bytes).map_err(|_| CodecError::Invalid("CURRENT encoding"))?;
        let name = name
            .strip_suffix('\n')
            .ok_or(CodecError::Invalid("CURRENT terminator"))?;
        let index = name
            .strip_prefix("gen-")
            .and_then(|value| value.strip_suffix(".bin"))
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(CodecError::Invalid("CURRENT generation name"))?;
        if name != generation_name(index) {
            return Err(CodecError::Invalid("CURRENT generation name"));
        }
        Ok(path.join(name))
    } else {
        Ok(path.to_path_buf())
    }
}

fn header(next_pass: u64, rows: u64, length: u64) -> [u8; 64] {
    let mut bytes = [0; 64];
    bytes[..8].copy_from_slice(&MAGIC);
    bytes[8..10].copy_from_slice(&1u16.to_le_bytes()); // major
    bytes[12..14].copy_from_slice(&KIND.to_le_bytes());
    bytes[16..24].copy_from_slice(&next_pass.to_le_bytes());
    // shard and width are zero (one variable-record segment).
    bytes[32..40].copy_from_slice(&rows.to_le_bytes());
    bytes[40..48].copy_from_slice(&length.to_le_bytes());
    bytes
}

fn read_header(bytes: &[u8; 64]) -> Result<(u64, u64, u64), CodecError> {
    let field = |start: usize| {
        u64::from_le_bytes(
            bytes[start..start + 8]
                .try_into()
                .expect("fixed header slice"),
        )
    };
    let next_pass = field(16);
    let rows = field(32);
    let length = field(40);
    // Compare canonical header, including all flags and reserved bytes.
    if *bytes != header(next_pass, rows, length) {
        return Err(CodecError::Invalid(
            "checkpoint magic, version, kind or reserved fields",
        ));
    }
    Ok((next_pass, rows, length))
}

fn max_payload_bytes(limits: &RunLimits) -> Result<u64, CodecError> {
    let rows = u64::try_from(limits.max_rows).map_err(|_| CodecError::Invalid("row limit"))?;
    let slots = u64::try_from(limits.max_slots).map_err(|_| CodecError::Invalid("slot limit"))?;
    let path = u64::try_from(limits.max_path).map_err(|_| CodecError::Invalid("path limit"))?;
    path.checked_mul(2)
        .and_then(|value| value.checked_add(7))
        .and_then(|value| value.checked_mul(rows))
        .and_then(|value| value.checked_add(slots.checked_mul(17)?))
        .and_then(|value| value.checked_add(FIXED_PAYLOAD_BYTES))
        .ok_or(CodecError::Invalid("payload limit overflow"))
}

fn physical_hash(reader: &mut impl Read) -> Result<[u8; 32], CodecError> {
    let mut hasher = blake3::Hasher::new();
    let mut bytes = [0u8; 8192];
    loop {
        let read = reader.read(&mut bytes)?;
        if read == 0 {
            return Ok(*hasher.finalize().as_bytes());
        }
        hasher.update(&bytes[..read]);
    }
}

struct PayloadReader<R> {
    reader: R,
    physical: blake3::Hasher,
    logical: LogicalHasher,
}

impl<R: Read> Read for PayloadReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = self.reader.read(bytes)?;
        self.physical.update(&bytes[..read]);
        self.logical.write_all(&bytes[..read])?;
        Ok(read)
    }
}

fn decode(
    file_path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
    retain: bool,
) -> Result<(SerialRun, CheckpointReceipt), CodecError> {
    limits.validate()?;
    let metadata = fs::symlink_metadata(file_path)?;
    if !metadata.file_type().is_file() {
        return Err(CodecError::Invalid("checkpoint must be a regular file"));
    }
    let file = File::open(file_path)?;
    let mut reader = BufReader::with_capacity(limits.scratch_bytes.min(8192), file);
    let encoded_header = digest::read_array(&mut reader)?;
    let (generation, count, length) = read_header(&encoded_header)?;
    let exact_length = HEADER_BYTES
        .checked_add(length)
        .and_then(|n| n.checked_add(HASH_BYTES))
        .ok_or(CodecError::Invalid("file length overflow"))?;
    if length < FIXED_PAYLOAD_BYTES
        || length > max_payload_bytes(limits)?
        || exact_length != metadata.len()
        || count > (length - FIXED_PAYLOAD_BYTES) / 41
        || usize::try_from(count).map_or(true, |n| n > limits.max_rows)
    {
        return Err(CodecError::Invalid(
            "checkpoint length or record count exceeds bounds",
        ));
    }
    let mut physical = blake3::Hasher::new();
    physical.update(&encoded_header);
    let mut payload = PayloadReader {
        reader: (&mut reader).take(length),
        physical,
        logical: LogicalHasher::new(),
    };
    let identity = digest::read_identity(&mut payload)?;
    if identity != *expected || digest::read_limits(&mut payload)? != *limits {
        return Err(CodecError::Invalid(
            "checkpoint identity or limits mismatch",
        ));
    }
    let next_pass = digest::read_u64(&mut payload)?;
    if next_pass != generation
        || identity.stop_after_passes == 0
        || next_pass > identity.stop_after_passes
    {
        return Err(CodecError::Invalid("checkpoint boundary"));
    }
    let mut seat_passes = [0; 6];
    for (seat, counter) in seat_passes.iter_mut().enumerate() {
        *counter = digest::read_u64(&mut payload)?;
        if *counter != next_pass / 6 + u64::from((seat as u64) < next_pass % 6) {
            return Err(CodecError::Invalid("seat pass counters"));
        }
    }
    let counters = digest::read_counters(&mut payload)?;
    if digest::read_u64(&mut payload)? != count {
        return Err(CodecError::Invalid("record count mismatch"));
    }
    let mut rows = BTreeMap::new();
    let mut previous: Option<DecisionKey> = None;
    let mut usage = crate::map::MapUsage::default();
    let mut street_rows = [0u64; 4];
    let rules = crate::adapter::reference_rules()?;
    if rules.fingerprint().as_bytes() != &expected.rules
        || rinnegan_abstraction::MenuId::SmallV1.digest().as_bytes() != &expected.menu
    {
        return Err(CodecError::Invalid("checkpoint rules or menu fingerprint"));
    }
    for _ in 0..count {
        let key = digest::read_key(&mut payload, limits)?;
        let last = if retain {
            rows.last_key_value().map(|(key, _)| key)
        } else {
            previous.as_ref()
        };
        if last.is_some_and(|last| last >= &key) {
            return Err(CodecError::Invalid("duplicate or unsorted row key"));
        }
        let actions = digest::read_actions(&mut payload)?;
        let mut regrets = Vec::new();
        regrets
            .try_reserve_exact(actions.len())
            .map_err(|_| CodecError::Allocation)?;
        for _ in &actions {
            let regret = f64::from_bits(digest::read_u64(&mut payload)?);
            if !regret.is_finite() {
                return Err(CodecError::Invalid("nonfinite regret"));
            }
            regrets.push(regret);
        }
        let row = Row { actions, regrets };
        crate::map::validate_row(&key, &row, limits.max_path)?;
        crate::adapter::validate_key_and_actions(&key, &row.actions, &rules)?;
        usage.add_row(&key, &row, *limits)?;
        let index = match key.street {
            rinnegan_game::Street::Preflop => 0,
            rinnegan_game::Street::Flop => 1,
            rinnegan_game::Street::Turn => 2,
            rinnegan_game::Street::River => 3,
        };
        street_rows[index] = street_rows[index]
            .checked_add(1)
            .ok_or(CodecError::Invalid("street row count overflow"))?;
        if retain {
            rows.insert(key, row);
        } else {
            previous = Some(key);
        }
    }
    if payload.reader.limit() != 0 {
        return Err(CodecError::Invalid("trailing checkpoint payload bytes"));
    }
    let file_checksum = payload.physical.finalize();
    let logical_digest = payload.logical.digest();
    if digest::read_array::<32>(&mut reader)? != *file_checksum.as_bytes() {
        return Err(CodecError::Invalid("checkpoint checksum mismatch"));
    }
    if reader.read(&mut [0u8; 1])? != 0 {
        return Err(CodecError::Invalid("trailing checkpoint file bytes"));
    }
    if street_rows
        .iter()
        .zip(&counters.streets)
        .any(|(&n, street)| n != street.new_rows)
    {
        return Err(CodecError::Invalid("street row counters"));
    }
    let run = SerialRun {
        identity,
        limits: *limits,
        rows,
        next_pass,
        seat_passes,
        counters,
    };
    if retain {
        run.validate_run()?;
        if digest::logical_digest(&run)? != logical_digest {
            return Err(CodecError::Invalid("logical digest mismatch"));
        }
    }
    Ok((
        run,
        CheckpointReceipt {
            path: file_path.to_path_buf(),
            next_pass,
            logical_digest,
            file_checksum: file_checksum.to_hex().to_string(),
            rows: count,
        },
    ))
}

/// Load into a private, bounded map. Never writes CURRENT or generations.
pub fn load_checkpoint(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
) -> Result<SerialRun, CodecError> {
    Ok(load_checkpoint_with_receipt(path, expected, limits)?.0)
}

/// Like `load_checkpoint`, also return the verified physical and logical identities.
pub fn load_checkpoint_with_receipt(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
) -> Result<(SerialRun, CheckpointReceipt), CodecError> {
    let from_directory = path.is_dir();
    let path = checkpoint_path(path)?;
    let result = decode(&path, expected, limits, true)?;
    if from_directory
        && path.file_name().and_then(|name| name.to_str())
            != Some(generation_name(result.0.next_pass).as_str())
    {
        return Err(CodecError::Invalid(
            "CURRENT boundary differs from generation",
        ));
    }
    Ok(result)
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> Result<(), CodecError> {
    File::open(path)?.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> Result<(), CodecError> {
    // File contents are synced on Windows. Directory power-loss durability is
    // outside this micro codec's verified contract.
    Ok(())
}

/// Publish a staged immutable generation, then atomically replace CURRENT.
/// The existing map is never cloned for staged validation.
pub fn save_checkpoint(directory: &Path, run: &SerialRun) -> Result<CheckpointReceipt, CodecError> {
    let logical_digest = digest::logical_digest(run)?;
    let rows = u64::try_from(run.rows.len()).map_err(|_| CodecError::Invalid("row count"))?;
    fs::create_dir_all(directory)?;
    if directory.join("CURRENT").exists() {
        let current_path = checkpoint_path(directory)?;
        let mut current = File::open(current_path)?;
        let (boundary, _, _) = read_header(&digest::read_array(&mut current)?)?;
        if boundary > run.next_pass {
            return Err(CodecError::Invalid(
                "checkpoint boundary cannot move backwards",
            ));
        }
    }
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    {
        let mut writer =
            BufWriter::with_capacity(run.limits.scratch_bytes.min(8192), staged.as_file_mut());
        writer.write_all(&[0; 64])?;
        digest::write_payload(&mut writer, run)?;
        writer.flush()?;
    }
    let file = staged.as_file_mut();
    let length = file
        .stream_position()?
        .checked_sub(HEADER_BYTES)
        .ok_or(CodecError::Invalid("payload length"))?;
    if length > max_payload_bytes(&run.limits)? {
        return Err(CodecError::Invalid(
            "checkpoint payload exceeds reservation",
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header(run.next_pass, rows, length))?;
    file.seek(SeekFrom::Start(0))?;
    let checksum = physical_hash(&mut *file)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(&checksum)?;
    file.sync_all()?;

    let (_, mut receipt) = decode(staged.path(), &run.identity, &run.limits, false)?;
    if receipt.logical_digest != logical_digest {
        return Err(CodecError::Invalid(
            "staged checkpoint logical digest mismatch",
        ));
    }

    let name = generation_name(run.next_pass);
    let destination = directory.join(&name);
    match staged.persist_noclobber(&destination) {
        Ok(_) => {}
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            let (_, existing) = decode(&destination, &run.identity, &run.limits, false)?;
            if existing.file_checksum != receipt.file_checksum {
                return Err(CodecError::Invalid(
                    "immutable generation already exists with different content",
                ));
            }
        }
        Err(error) => return Err(CodecError::Io(error.error)),
    }
    sync_directory(directory)?;

    let mut pointer = tempfile::NamedTempFile::new_in(directory)?;
    writeln!(pointer, "{name}")?;
    pointer.as_file().sync_all()?;
    pointer
        .persist(directory.join("CURRENT"))
        .map_err(|error| CodecError::Io(error.error))?;
    sync_directory(directory)?;
    receipt.path = destination;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rinnegan_abstraction::MenuId;
    use rinnegan_cards::deal;
    use rinnegan_game::{HandContext, PublicState, Street};

    fn fixture() -> SerialRun {
        let rules = crate::adapter::reference_rules().unwrap();
        let context = HandContext::new("codec-fixture", deal(17, 0)).unwrap();
        let state = PublicState::with_context(&rules, &context).unwrap();
        let actor = state.snapshot().phase.actor().unwrap();
        let actions = MenuId::SmallV1
            .generate(&state, actor)
            .unwrap()
            .actions()
            .to_vec();
        let key = DecisionKey {
            path: Vec::new(),
            street: Street::Preflop,
            actor,
            bucket: 0,
        };
        let identity = RunIdentity {
            experiment: [1; 32],
            rules: *rules.fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            artifact: [2; 32],
            seed: 17,
            stop_after_passes: 120,
        };
        let mut run = SerialRun::new(identity, RunLimits::default()).unwrap();
        let width = actions.len();
        let mut regrets = vec![0.0; width];
        regrets[0] = -0.0;
        regrets[1] = -1.5;
        run.rows.insert(key, Row { actions, regrets });
        run.next_pass = 1;
        run.seat_passes[0] = 1;
        run.counters.streets[0].new_rows = 1;
        run.counters.streets[0].target_visits = 1;
        run.counters.streets[0].assignments = 1;
        run.counters.streets[0].action_slots = width as u64;
        run.counters.terminals = width as u64;
        run.validate_run().unwrap();
        run
    }

    fn resign(bytes: &mut [u8]) {
        let end = bytes.len() - 32;
        let hash = blake3::hash(&bytes[..end]);
        bytes[end..].copy_from_slice(hash.as_bytes());
    }

    #[test]
    fn header_offsets_are_frozen() {
        let encoded = header(17, 25, 1000);
        assert_eq!(&encoded[..16], b"RINM7CHK\x01\x00\x00\x00\x01\x00\x00\x00");
        assert_eq!(&encoded[16..24], &17u64.to_le_bytes());
        assert_eq!(&encoded[24..32], &[0; 8]);
        assert_eq!(&encoded[32..40], &25u64.to_le_bytes());
        assert_eq!(&encoded[40..48], &1000u64.to_le_bytes());
        assert_eq!(&encoded[48..64], &[0; 16]);
        assert_eq!(read_header(&encoded).unwrap(), (17, 25, 1000));
    }

    #[test]
    fn immutable_generation_and_zero_work_restore() {
        let temp = tempfile::tempdir().unwrap();
        let mut run = fixture();
        let saved = save_checkpoint(temp.path(), &run).unwrap();
        let original = fs::read(&saved.path).unwrap();
        let current = fs::read(temp.path().join("CURRENT")).unwrap();
        let restored = load_checkpoint(temp.path(), &run.identity, &run.limits).unwrap();
        assert_eq!(
            digest::logical_digest(&restored).unwrap(),
            saved.logical_digest
        );
        let regret = restored.rows.values().next().unwrap().regrets[0];
        assert_eq!(
            regret.to_bits(),
            (-0.0f64).to_bits(),
            "signed zero must round-trip"
        );
        assert_eq!(fs::read(&saved.path).unwrap(), original);
        assert_eq!(fs::read(temp.path().join("CURRENT")).unwrap(), current);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);

        // A competing snapshot with the same boundary must never replace a generation.
        run.rows.values_mut().next().unwrap().regrets[0] = 3.0;
        assert!(save_checkpoint(temp.path(), &run).is_err());
        assert_eq!(fs::read(&saved.path).unwrap(), original);
        assert_eq!(fs::read(temp.path().join("CURRENT")).unwrap(), current);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    #[test]
    fn checksummed_semantic_corruption_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let run = fixture();
        let saved = save_checkpoint(temp.path(), &run).unwrap();
        let original = fs::read(&saved.path).unwrap();
        let corrupt = temp.path().join("corrupt.bin");
        let verify_reject = |mut changed: Vec<u8>| {
            resign(&mut changed);
            fs::write(&corrupt, changed).unwrap();
            assert!(load_checkpoint(&corrupt, &run.identity, &run.limits).is_err());
        };

        // Size, tag, seat counter, preflop bucket, order, and numerical checks are
        // exercised with a valid physical hash rather than only testing hash failure.
        for (offset, value) in [
            (48, 1),
            (64 + 64, 0),
            (64 + 208, 2),
            (64 + FIXED_PAYLOAD_BYTES as usize + 4, 255),
            (64 + FIXED_PAYLOAD_BYTES as usize + 6, 255),
            (64 + FIXED_PAYLOAD_BYTES as usize + 7, 255),
        ] {
            let mut changed = original.clone();
            changed[offset] = if value == changed[offset] {
                value ^ 1
            } else {
                value
            };
            verify_reject(changed);
        }
        let mut nan = original.clone();
        let end = nan.len() - 32;
        nan[end - 8..end].copy_from_slice(&f64::NAN.to_bits().to_le_bytes());
        verify_reject(nan);

        let mut duplicate = original.clone();
        let start = HEADER_BYTES as usize + FIXED_PAYLOAD_BYTES as usize;
        let record = original[start..original.len() - 32].to_vec();
        duplicate.splice(original.len() - 32..original.len() - 32, record);
        let payload_length = (duplicate.len() - HEADER_BYTES as usize - 32) as u64;
        duplicate[..64].copy_from_slice(&header(1, 2, payload_length));
        duplicate[start - 8..start].copy_from_slice(&2u64.to_le_bytes());
        verify_reject(duplicate);

        // A literal flipped bit, shortened record and trailing bytes all fail.
        let mut flipped = original.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        for data in [
            flipped,
            original[..original.len() - 1].to_vec(),
            [original.clone(), vec![0]].concat(),
        ] {
            fs::write(&corrupt, data).unwrap();
            assert!(load_checkpoint(&corrupt, &run.identity, &run.limits).is_err());
        }
        let mut wrong = run.identity;
        wrong.artifact[0] ^= 1;
        assert!(load_checkpoint(temp.path(), &wrong, &run.limits).is_err());
        assert_eq!(fs::read(&saved.path).unwrap(), original);
    }
}
