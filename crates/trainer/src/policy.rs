//! Bounded immutable micro current-policy export and independent lookup.
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    mem::size_of,
    path::{Path, PathBuf},
};

use rinnegan_abstraction::{
    MAX_MENU_WIDTH, MenuId,
    artifact::{ArtifactError, VerifiedArtifact},
    cache::AssignmentCache,
};
use rinnegan_cfr::{CfrError, full::regret_matching};
use rinnegan_game::{
    Action, ActionError, HandContext, ObservationError, PublicEvent, PublicState, ValidatedRules,
    apply, legal_actions, observe_actor, reveal_next,
};
use serde::Serialize;
use thiserror::Error;

use crate::{
    DecisionKey, PathEdge, RunIdentity, RunLimits, SerialRun, TrainError, adapter,
    digest::{
        read_actions, read_identity, read_key_with_buckets, write_actions, write_identity,
        write_key,
    },
    micro_io::CodecError,
    resident::ResidentRun,
};

const MAGIC: &[u8; 8] = b"RNGPOL01";
// Includes immutable policy, layout, fixed seat order, and fallback identities.
const CONTRACT: &[u8] =
    b"current-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-v1";
pub const POLICY_MASS_TOLERANCE: f64 = 1e-6;

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("policy I/O: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Codec(#[from] CodecError),
    #[error(transparent)]
    Train(#[from] TrainError),
    #[error(transparent)]
    Game(#[from] ActionError),
    #[error(transparent)]
    Observation(#[from] ObservationError),
    #[error(transparent)]
    Menu(#[from] rinnegan_abstraction::MenuError),
    #[error(transparent)]
    CardArtifact(#[from] ArtifactError),
    #[error(transparent)]
    Cfr(#[from] CfrError),
    #[error("incompatible policy: {0}")]
    Incompatible(&'static str),
    #[error("off-tree legal action {0:?}")]
    OffTree(Action),
    #[error("invalid policy data: {0}")]
    Invalid(&'static str),
    #[error("policy capacity exceeded")]
    Capacity,
}

impl From<rinnegan_store::StoreError> for PolicyError {
    fn from(error: rinnegan_store::StoreError) -> Self {
        Self::Train(TrainError::Store(error))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PolicyReceipt {
    pub path: PathBuf,
    pub next_pass: u64,
    pub rows: u64,
    pub policy_digest: String,
    pub file_checksum: String,
    pub rows_by_street: [u64; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub struct PolicyRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub probabilities: Vec<f32>,
}

/// Verified immutable inference representation. Sorted records support exact
/// lookup and distinguish a missing decision path from a missing bucket.
#[derive(Debug)]
pub struct Policy {
    identity: RunIdentity,
    limits: RunLimits,
    buckets: [u16; 3],
    source_boundary: u64,
    rows: Vec<PolicyRow>,
    rows_by_street: [u64; 4],
    policy_digest: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum LookupCategory {
    Exact,
    UnseenHistory,
    UnseenBucket,
    Forced,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lookup {
    pub category: LookupCategory,
    pub key: Option<DecisionKey>,
    pub actions: Vec<Action>,
    pub probabilities: Vec<f32>,
    pub policy_digest: String,
}

struct HashWriter<W> {
    inner: W,
    hasher: blake3::Hasher,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct HashReader<R> {
    inner: R,
    hasher: blake3::Hasher,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(bytes)?;
        self.hasher.update(&bytes[..read]);
        Ok(read)
    }
}

fn read_u64(reader: &mut impl Read) -> Result<u64, PolicyError> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_u32(reader: &mut impl Read) -> Result<u32, PolicyError> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

use crate::map::street_index;

fn validate_probability_row(row: &[f32]) -> Result<(), PolicyError> {
    let sum: f64 = row.iter().map(|&p| f64::from(p)).sum();
    if !(2..=MAX_MENU_WIDTH).contains(&row.len())
        || row
            .iter()
            .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        || (sum - 1.0).abs() > POLICY_MASS_TOLERANCE
    {
        return Err(PolicyError::Invalid("probability width, mass or value"));
    }
    Ok(())
}

pub fn current_probabilities(regrets: &[f64]) -> Result<Vec<f32>, PolicyError> {
    let probabilities: Vec<_> = regret_matching(regrets)?
        .into_iter()
        .map(|probability| probability as f32)
        .collect();
    validate_probability_row(&probabilities)?;
    Ok(probabilities)
}

fn row_count_by_street(run: &SerialRun) -> Result<[u64; 4], PolicyError> {
    let mut counts = [0_u64; 4];
    for key in run.rows.keys() {
        let count = &mut counts[street_index(key.street)];
        *count = count.checked_add(1).ok_or(PolicyError::Capacity)?;
    }
    Ok(counts)
}

fn check_identity(identity: &RunIdentity) -> Result<(), PolicyError> {
    if identity.menu != *MenuId::SmallV1.digest().as_bytes() {
        return Err(PolicyError::Incompatible("menu identity"));
    }
    if identity.stop_after_passes == 0 {
        return Err(PolicyError::Invalid("source schedule"));
    }
    Ok(())
}

/// Compare an already installed regular file with the staged export in fixed
/// buffers. Never open symlinks or special files as idempotent destinations.
fn identical_export(staged: &Path, installed: &Path) -> Result<bool, PolicyError> {
    let metadata = std::fs::symlink_metadata(installed)?;
    if !metadata.file_type().is_file() {
        return Ok(false);
    }
    let mut staged = File::open(staged)?;
    let mut installed = File::open(installed)?;
    let mut remaining = staged.metadata()?.len();
    if installed.metadata()?.len() != remaining {
        return Ok(false);
    }
    let mut left = [0; 8192];
    let mut right = [0; 8192];
    while remaining != 0 {
        let n = remaining.min(left.len() as u64) as usize;
        staged.read_exact(&mut left[..n])?;
        installed.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    Ok(staged.read(&mut left[..1])? == 0 && installed.read(&mut right[..1])? == 0)
}

/// Emit only ordered actions and current f32 probabilities. Binary64 regret
/// data never enters the export. Publication is atomic without replacement.
/// An identical existing regular file is an idempotent success.
pub fn export_policy(path: &Path, run: &SerialRun) -> Result<PolicyReceipt, PolicyError> {
    run.validate_run()?;
    let counts = row_count_by_street(run)?;
    let rows = u64::try_from(run.rows.len()).map_err(|_| PolicyError::Capacity)?;
    export_ordered(
        path,
        &run.identity,
        &run.limits,
        run.next_pass,
        rows,
        counts,
        [4; 3],
        |writer| {
            for (key, row) in &run.rows {
                write_policy_row(writer, key, &row.actions, &row.regrets)?;
            }
            Ok(())
        },
    )
}

/// Stream the existing policy format directly from the committed resident
/// store. The policy's bytes are identical to the serial reference export.
pub fn export_resident_policy(
    path: &Path,
    run: &ResidentRun,
) -> Result<PolicyReceipt, PolicyError> {
    let rows = u64::try_from(run.store().row_count()).map_err(|_| PolicyError::Capacity)?;
    let counts = run.counters().streets.map(|counter| counter.new_rows);
    if checked_sum(counts)? != rows {
        return Err(PolicyError::Invalid("resident policy row counts"));
    }
    export_ordered(
        path,
        &run.identity(),
        &run.limits(),
        run.next_pass(),
        rows,
        counts,
        run.buckets(),
        |writer| {
            run.visit_rows(|key, actions, regrets| write_policy_row(writer, key, actions, regrets))
        },
    )
}

fn write_policy_row(
    mut writer: &mut dyn Write,
    key: &DecisionKey,
    actions: &[Action],
    regrets: &[f64],
) -> Result<(), PolicyError> {
    write_key(&mut writer, key)?;
    write_actions(&mut writer, actions)?;
    for probability in current_probabilities(regrets)? {
        writer.write_all(&probability.to_bits().to_le_bytes())?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // Explicit verified export contract.
fn export_ordered(
    path: &Path,
    identity: &RunIdentity,
    limits: &RunLimits,
    next_pass: u64,
    rows: u64,
    counts: [u64; 4],
    buckets: [u16; 3],
    write_rows: impl FnOnce(&mut dyn Write) -> Result<(), PolicyError>,
) -> Result<PolicyReceipt, PolicyError> {
    check_identity(identity)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let (digest, checksum) = {
        let mut writer = HashWriter {
            inner: BufWriter::new(file.as_file_mut()),
            hasher: blake3::Hasher::new(),
        };
        writer.write_all(MAGIC)?;
        writer.write_all(CONTRACT)?;
        write_identity(&mut writer, identity)?;
        writer.write_all(&next_pass.to_le_bytes())?;
        writer.write_all(&rows.to_le_bytes())?;
        for count in counts {
            writer.write_all(&count.to_le_bytes())?;
        }
        write_rows(&mut writer)?;
        let digest = writer.hasher.finalize();
        // Footer is the digest of all preceding bytes. File checksum includes
        // the footer and is kept separately from logical policy identity.
        writer.write_all(digest.as_bytes())?;
        writer.flush()?;
        (digest, writer.hasher.finalize())
    };
    file.as_file().sync_all()?;
    // Verify staged bytes and immutable row invariants before publication.
    let verified = decode_policy(file.path(), identity, limits, false, buckets)?;
    if verified.source_boundary != next_pass || verified.policy_digest != digest.to_hex().as_str() {
        return Err(PolicyError::Invalid("staged export identity"));
    }
    if let Err(error) = file.persist_noclobber(path) {
        if error.error.kind() != io::ErrorKind::AlreadyExists {
            return Err(PolicyError::Io(error.error));
        }
        if !identical_export(error.file.path(), path)? {
            return Err(PolicyError::Invalid(
                "existing policy output differs or is not a regular file",
            ));
        }
    }
    Ok(PolicyReceipt {
        path: path.to_path_buf(),
        next_pass,
        rows,
        policy_digest: digest.to_hex().to_string(),
        file_checksum: checksum.to_hex().to_string(),
        rows_by_street: counts,
    })
}

fn checked_sum(values: [u64; 4]) -> Result<u64, PolicyError> {
    values.into_iter().try_fold(0_u64, |sum, value| {
        sum.checked_add(value).ok_or(PolicyError::Capacity)
    })
}

/// Decode an immutable policy under the caller's validated experiment and
/// resource limits. Nothing is made available until the entire checksum,
/// identities, bounded record counts and canonical ordering are checked.
pub fn load_policy(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
) -> Result<Policy, PolicyError> {
    load_policy_with_profile(path, expected, limits, [4; 3])
}

pub fn load_policy_with_profile(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
    buckets: [u16; 3],
) -> Result<Policy, PolicyError> {
    decode_policy(path, expected, limits, true, buckets)
}

fn decode_policy(
    path: &Path,
    expected: &RunIdentity,
    limits: &RunLimits,
    retain: bool,
    buckets: [u16; 3],
) -> Result<Policy, PolicyError> {
    adapter::supported_buckets(buckets)?;
    check_identity(expected)?;
    limits.validate()?;
    let rules = adapter::reference_rules()?;
    if expected.rules != *rules.fingerprint().as_bytes() {
        return Err(PolicyError::Incompatible("rules identity"));
    }
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(PolicyError::Invalid("policy must be a regular file"));
    }
    // The local12 streaming verification path retains at most two rows.
    // Its serialized file ceiling follows admitted row and slot geometry.
    let streaming = !retain && buckets == [12; 3];
    let row_bytes = limits
        .max_path
        .checked_mul(2)
        .and_then(|n| n.checked_add(7))
        .ok_or(PolicyError::Capacity)?;
    let max_file = if streaming {
        limits
            .max_rows
            .checked_mul(row_bytes)
            .and_then(|n| n.checked_add(limits.max_slots.checked_mul(13)?))
    } else {
        Some(limits.map_bytes)
    }
    .and_then(|n| n.checked_add(4096))
    .ok_or(PolicyError::Capacity)?;
    if metadata.len() > u64::try_from(max_file).map_err(|_| PolicyError::Capacity)? {
        return Err(PolicyError::Capacity);
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() || opened.len() != metadata.len() {
        return Err(PolicyError::Invalid("policy changed before opening"));
    }
    let mut reader = HashReader {
        inner: BufReader::with_capacity(limits.scratch_bytes.min(8192), file),
        hasher: blake3::Hasher::new(),
    };
    let mut magic = [0; 8];
    reader.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(PolicyError::Invalid("policy file kind or version"));
    }
    let mut contract = [0; CONTRACT.len()];
    reader.read_exact(&mut contract)?;
    if contract != CONTRACT {
        return Err(PolicyError::Incompatible("policy convention"));
    }
    let identity = read_identity(&mut reader)?;
    if identity != *expected {
        return Err(PolicyError::Incompatible(
            "experiment, artifact, rules or menu identity",
        ));
    }
    let source_boundary = read_u64(&mut reader)?;
    if source_boundary > identity.stop_after_passes {
        return Err(PolicyError::Invalid("source boundary"));
    }
    let count = usize::try_from(read_u64(&mut reader)?).map_err(|_| PolicyError::Capacity)?;
    let mut counts = [0; 4];
    for n in &mut counts {
        *n = read_u64(&mut reader)?;
    }
    let mut committed_bytes = if streaming {
        2 * size_of::<PolicyRow>()
    } else {
        count
            .checked_mul(size_of::<PolicyRow>())
            .ok_or(PolicyError::Capacity)?
    };
    if count > limits.max_rows
        || committed_bytes > limits.map_bytes
        || checked_sum(counts)? != u64::try_from(count).map_err(|_| PolicyError::Capacity)?
    {
        return Err(PolicyError::Capacity);
    }
    let mut rows: Vec<PolicyRow> = Vec::new();
    if retain {
        rows.try_reserve_exact(count)
            .map_err(|_| PolicyError::Capacity)?;
        committed_bytes = rows
            .capacity()
            .checked_mul(size_of::<PolicyRow>())
            .ok_or(PolicyError::Capacity)?;
    }
    let mut previous: Option<PolicyRow> = None;
    let mut actual_counts = [0_u64; 4];
    let mut slots = 0_usize;
    for _ in 0..count {
        let key = read_key_with_buckets(&mut reader, limits, buckets)?;
        if previous
            .as_ref()
            .is_some_and(|previous| previous.key >= key)
        {
            return Err(PolicyError::Invalid("duplicate or unsorted policy key"));
        }
        let actions = read_actions(&mut reader)?;
        if let Some(previous) = previous.as_ref().filter(|previous| {
            previous.key.path == key.path
                && previous.key.street == key.street
                && previous.key.actor == key.actor
        }) {
            if previous.actions != actions {
                return Err(PolicyError::Incompatible(
                    "different action ordering at one public decision",
                ));
            }
        } else {
            adapter::validate_key_and_actions_with_buckets(&key, &actions, &rules, buckets)?;
        }
        slots = slots
            .checked_add(actions.len())
            .ok_or(PolicyError::Capacity)?;
        if slots > limits.max_slots {
            return Err(PolicyError::Capacity);
        }
        let mut probabilities = Vec::new();
        probabilities
            .try_reserve_exact(actions.len())
            .map_err(|_| PolicyError::Capacity)?;
        for _ in 0..actions.len() {
            probabilities.push(f32::from_bits(read_u32(&mut reader)?));
        }
        validate_probability_row(&probabilities)?;
        let key_bytes = key
            .path
            .capacity()
            .checked_mul(size_of::<PathEdge>())
            .ok_or(PolicyError::Capacity)?;
        let action_bytes = actions
            .capacity()
            .checked_mul(size_of::<Action>())
            .ok_or(PolicyError::Capacity)?;
        let probability_bytes = probabilities
            .capacity()
            .checked_mul(size_of::<f32>())
            .ok_or(PolicyError::Capacity)?;
        let row_charge = key_bytes
            .checked_add(action_bytes)
            .and_then(|n| n.checked_add(probability_bytes))
            .ok_or(PolicyError::Capacity)?;
        if streaming {
            // Previous and current row buffers may coexist.
            let previous_charge = previous.as_ref().map_or(0, |row| {
                row.key.path.capacity() * size_of::<PathEdge>()
                    + row.actions.capacity() * size_of::<Action>()
                    + row.probabilities.capacity() * size_of::<f32>()
            });
            let simultaneous = committed_bytes
                .checked_add(row_charge)
                .and_then(|n| n.checked_add(previous_charge))
                .and_then(|n| n.checked_add(8192))
                .ok_or(PolicyError::Capacity)?;
            if simultaneous > limits.scratch_bytes {
                return Err(PolicyError::Capacity);
            }
        } else {
            committed_bytes = committed_bytes
                .checked_add(row_charge)
                .ok_or(PolicyError::Capacity)?;
            if committed_bytes > limits.map_bytes {
                return Err(PolicyError::Capacity);
            }
        }
        let street_count = &mut actual_counts[street_index(key.street)];
        *street_count = street_count.checked_add(1).ok_or(PolicyError::Capacity)?;
        let prior = previous.replace(PolicyRow {
            key,
            actions,
            probabilities,
        });
        if retain && let Some(prior) = prior {
            rows.push(prior);
        }
    }
    if retain && let Some(prior) = previous {
        rows.push(prior);
    }
    if actual_counts != counts {
        return Err(PolicyError::Invalid("per-street row counts"));
    }
    let digest = reader.hasher.finalize();
    let mut footer = [0; 32];
    reader.inner.read_exact(&mut footer)?;
    if digest.as_bytes() != &footer {
        return Err(PolicyError::Invalid("policy checksum mismatch"));
    }
    if reader.inner.read(&mut [0])? != 0 {
        return Err(PolicyError::Invalid("trailing policy bytes"));
    }
    Ok(Policy {
        identity,
        limits: *limits,
        buckets,
        source_boundary,
        rows,
        rows_by_street: counts,
        policy_digest: digest.to_hex().to_string(),
    })
}

impl Policy {
    pub fn identity(&self) -> &RunIdentity {
        &self.identity
    }
    pub fn rows(&self) -> &[PolicyRow] {
        &self.rows
    }
    pub fn rows_by_street(&self) -> [u64; 4] {
        self.rows_by_street
    }
    pub fn source_boundary(&self) -> u64 {
        self.source_boundary
    }
    pub fn policy_digest(&self) -> &str {
        &self.policy_digest
    }
    pub fn limits(&self) -> &RunLimits {
        &self.limits
    }

    fn classify(&self, key: DecisionKey, actions: &[Action]) -> Result<Lookup, PolicyError> {
        let same_decision = |row: &PolicyRow| {
            row.key.path == key.path && row.key.street == key.street && row.key.actor == key.actor
        };
        let (category, probabilities) = match self.rows.binary_search_by(|row| row.key.cmp(&key)) {
            Ok(index) => {
                let row = &self.rows[index];
                if row.actions != actions {
                    return Err(PolicyError::Incompatible("regenerated action ordering"));
                }
                (LookupCategory::Exact, row.probabilities.clone())
            }
            Err(index) => {
                // All buckets of a public decision are adjacent when sorted.
                let known = self
                    .rows
                    .get(index)
                    .filter(|row| same_decision(row))
                    .or_else(|| {
                        index
                            .checked_sub(1)
                            .and_then(|i| self.rows.get(i))
                            .filter(|row| same_decision(row))
                    });
                if known.is_some_and(|row| row.actions != actions) {
                    return Err(PolicyError::Incompatible("regenerated action ordering"));
                }
                let category = if known.is_some() {
                    LookupCategory::UnseenBucket
                } else {
                    LookupCategory::UnseenHistory
                };
                (
                    category,
                    vec![1.0_f32 / actions.len() as f32; actions.len()],
                )
            }
        };
        Ok(Lookup {
            category,
            key: Some(key),
            actions: actions.to_vec(),
            probabilities,
            policy_digest: self.policy_digest.clone(),
        })
    }

    pub fn check_environment(
        &self,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
    ) -> Result<(), PolicyError> {
        if self.identity.rules != *rules.fingerprint().as_bytes()
            || self.identity.artifact != model.identity()
            || self.buckets != adapter::model_buckets(model)?
        {
            return Err(PolicyError::Incompatible("rules or card artifact identity"));
        }
        Ok(())
    }

    /// Reconstruct the public path and ordered menu before classifying a miss.
    /// No public API accepts caller-chosen action ordering.
    pub fn lookup(
        &self,
        state: &PublicState,
        context: &HandContext,
        rules: &ValidatedRules,
        model: &VerifiedArtifact,
        cache: &mut AssignmentCache,
    ) -> Result<Lookup, PolicyError> {
        self.check_environment(rules, model)?;
        let actor = state
            .snapshot()
            .phase
            .actor()
            .ok_or(PolicyError::Invalid("lookup requires a betting decision"))?;
        let path = reconstruct_path(state, context, rules, self.limits.max_path)?;
        let menu = MenuId::SmallV1.generate(state, actor)?;
        if menu.is_forced() {
            observe_actor(state, context.deal(), actor)?;
            return forced_lookup(menu.actions(), &self.policy_digest);
        }
        let key = adapter::decision_key(state, context, actor, &path, model, cache)?;
        self.classify(key, menu.actions())
    }
}

fn forced_lookup(actions: &[Action], policy_digest: &str) -> Result<Lookup, PolicyError> {
    if actions.len() != 1 {
        return Err(PolicyError::Invalid("forced menu width"));
    }
    Ok(Lookup {
        category: LookupCategory::Forced,
        key: None,
        actions: actions.to_vec(),
        probabilities: vec![1.0],
        policy_digest: policy_digest.to_owned(),
    })
}

/// A legal raise outside the exact menu must not translate to a neighboring
/// ordinal. Invalid actions fail as game errors rather than unseen history.
pub fn observed_ordinal(state: &PublicState, action: Action) -> Result<u8, PolicyError> {
    let actor = state
        .snapshot()
        .phase
        .actor()
        .ok_or(PolicyError::Invalid("observed action outside betting"))?;
    if !legal_actions(state, actor)?.contains(action) {
        return Err(PolicyError::Invalid("observed action is illegal"));
    }
    let menu = MenuId::SmallV1.generate(state, actor)?;
    let ordinal = menu
        .actions()
        .iter()
        .position(|&candidate| candidate == action)
        .ok_or(PolicyError::OffTree(action))?;
    u8::try_from(ordinal).map_err(|_| PolicyError::Capacity)
}

pub fn reconstruct_path(
    state: &PublicState,
    context: &HandContext,
    rules: &ValidatedRules,
    max_path: usize,
) -> Result<Vec<PathEdge>, PolicyError> {
    if state.snapshot().history.len() > max_path {
        return Err(PolicyError::Capacity);
    }
    let mut replayed = PublicState::with_context(rules, context)?;
    let mut path = Vec::new();
    path.try_reserve_exact(state.snapshot().history.len())
        .map_err(|_| PolicyError::Capacity)?;
    for event in &state.snapshot().history {
        match event {
            PublicEvent::Action(action) => {
                let ordinal = observed_ordinal(&replayed, action.action)?;
                replayed = apply(&replayed, action.actor, action.action)?;
                path.push(PathEdge::ActionOrdinal(ordinal));
            }
            PublicEvent::Reveal { street, .. } => {
                replayed = reveal_next(&replayed, context)?;
                path.push(PathEdge::Street(*street));
            }
            PublicEvent::Settlement { .. } => {
                return Err(PolicyError::Invalid("lookup after settlement"));
            }
        }
    }
    if replayed.snapshot() != state.snapshot() {
        return Err(PolicyError::Incompatible("public history does not replay"));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_forced_descriptor_needs_no_row_or_bucket() {
        // Reachable six-seat betting decisions always have two or more actions.
        // A one-action descriptor explicitly exercises the generic forced path.
        let lookup = forced_lookup(&[Action::Check], "fixture-policy").unwrap();
        assert_eq!(lookup.category, LookupCategory::Forced);
        assert!(lookup.key.is_none());
        assert_eq!(&lookup.actions, &[Action::Check]);
        assert_eq!(&lookup.probabilities, &[1.0]);
        assert!(forced_lookup(&[], "fixture-policy").is_err());
    }
}
