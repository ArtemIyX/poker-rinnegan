//! Immutable policy identities, logical keys and validated legacy wire decoding.
use crate::{RegretFormat, StoreError};
use rinnegan_abstraction::{DecisionMenu, MAX_MENU_WIDTH, MenuId};
use rinnegan_cards::{Card, deal};
use rinnegan_game::{
    Action, Chips, HandContext, Phase, PublicEvent, PublicState, RawRules, Seat, Street,
    ValidatedRules, apply, reveal_next,
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    fs::File,
    io::{self, BufReader, Read, Write},
    mem::size_of,
    path::Path,
};

#[derive(Debug, thiserror::Error)]
pub enum PolicyDecodeError {
    #[error("policy I/O: {0}")]
    Io(#[from] io::Error),
    #[error("invalid policy data: {0}")]
    Invalid(&'static str),
    #[error("incompatible policy: {0}")]
    Incompatible(&'static str),
    #[error("policy capacity exceeded")]
    Capacity,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Rules(#[from] rinnegan_game::RulesError),
    #[error(transparent)]
    Game(#[from] rinnegan_game::ActionError),
    #[error(transparent)]
    Menu(#[from] rinnegan_abstraction::MenuError),
}

pub const MAGIC: &[u8; 8] = b"RNGPOL01";
pub const INTEGER_MAGIC: &[u8; 8] = b"RNGPOL02";
pub const F32_STORAGE_MAGIC: &[u8; 8] = b"RNGPOL03";
pub const AVERAGED_MAGIC: &[u8; 8] = b"RNGPOL04";
pub const R2_STORAGE_MAGIC: &[u8; 8] = b"RNGPOL05";
pub const R2_STORAGE_PROVENANCE: &[u8] = b"f64-le/lazy-linear-k-over-t-v1/adjacent-pair-v1";
pub const AVERAGED_CONTRACT: &[u8] = b"average-export-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-and-undefined-v1";
pub const CURRENT_POLICY_ID: &str = "current-v1";
pub const PREFLOP_POLICY_ID: &str = "pf-sampled-v1";
pub const SNAPSHOT_POLICY_ID: &str = "snapshot-v1";
pub const F32_STORAGE_PROVENANCE: &[u8] = b"f32-le/f32-epoch-add-v1/adjacent-pair-v1";
pub const INTEGER_PROVENANCE: &[u8] = b"i32-le/ties-even/epoch-sum-v1/adjacent-pair-v1";
// Includes immutable policy, layout, fixed seat order, and fallback identities.
pub const CONTRACT: &[u8] =
    b"current-v1/f32-le/exact-public-path-v1/BTN-SB-BB-UTG-HJ-CO/uniform-unseen-v1";
pub const POLICY_MASS_TOLERANCE: f64 = 1e-6;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PathEdge {
    ActionOrdinal(u8),
    Street(Street),
}

pub const fn street_index(street: Street) -> usize {
    match street {
        Street::Preflop => 0,
        Street::Flop => 1,
        Street::Turn => 2,
        Street::River => 3,
    }
}

impl PathEdge {
    pub fn encoded(self) -> (u8, u8) {
        match self {
            Self::ActionOrdinal(index) => (0, index),
            Self::Street(street) => (1, street_index(street) as u8),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionKey {
    pub path: Vec<PathEdge>,
    pub street: Street,
    pub actor: Seat,
    pub bucket: u16,
}

impl Ord for DecisionKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.path
            .iter()
            .map(|edge| edge.encoded())
            .cmp(other.path.iter().map(|edge| edge.encoded()))
            .then_with(|| street_index(self.street).cmp(&street_index(other.street)))
            .then_with(|| self.actor.index().cmp(&other.actor.index()))
            .then_with(|| self.bucket.cmp(&other.bucket))
    }
}
impl PartialOrd for DecisionKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunIdentity {
    pub experiment: [u8; 32],
    pub rules: [u8; 32],
    pub menu: [u8; 32],
    pub artifact: [u8; 32],
    pub seed: u64,
    pub stop_after_passes: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AveragePolicyMode {
    PreflopOnly,
    PostflopOnly,
    Combined,
}

impl AveragePolicyMode {
    pub const fn id(self) -> &'static str {
        match self {
            Self::PreflopOnly => PREFLOP_POLICY_ID,
            Self::PostflopOnly => SNAPSHOT_POLICY_ID,
            Self::Combined => "combined-v1",
        }
    }

    pub const fn has_preflop(self) -> bool {
        matches!(self, Self::PreflopOnly | Self::Combined)
    }

    pub const fn has_postflop(self) -> bool {
        matches!(self, Self::PostflopOnly | Self::Combined)
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            PREFLOP_POLICY_ID => Some(Self::PreflopOnly),
            SNAPSHOT_POLICY_ID => Some(Self::PostflopOnly),
            "combined-v1" => Some(Self::Combined),
            _ => None,
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::PreflopOnly => 1,
            Self::PostflopOnly => 2,
            Self::Combined => 3,
        }
    }

    fn street_codes(self) -> [u8; 4] {
        let post = if self.has_postflop() { 2 } else { 0 };
        [u8::from(self.has_preflop()), post, post, post]
    }

    pub fn street_policy_ids(self) -> [&'static str; 4] {
        let post = if self.has_postflop() {
            SNAPSHOT_POLICY_ID
        } else {
            CURRENT_POLICY_ID
        };
        [
            if self.has_preflop() {
                PREFLOP_POLICY_ID
            } else {
                CURRENT_POLICY_ID
            },
            post,
            post,
            post,
        ]
    }
}

/// Independently versioned provenance. Source digests identify immutable
/// contributions and exclude physical checkpoint cadence from policy identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AveragePolicyProvenance {
    pub mode: AveragePolicyMode,
    pub window_start: u64,
    pub warmup_end: u64,
    pub first_boundary: u64,
    pub interval: u64,
    pub sample_count: u64,
    pub completed_samples: u64,
    pub parent_digest: Option<[u8; 32]>,
    pub preflop_digest: Option<[u8; 32]>,
    pub postflop_digest: Option<[u8; 32]>,
}

impl AveragePolicyProvenance {
    pub fn validate(&self, source_boundary: u64) -> Result<(), PolicyDecodeError> {
        if self.interval == 0
            || self.warmup_end < self.window_start
            || self.completed_samples == 0
            || self.completed_samples > self.sample_count
            || self.first_boundary <= self.window_start
            || self.first_boundary <= self.warmup_end
            || self.preflop_digest.is_some() != self.mode.has_preflop()
            || self.postflop_digest.is_some() != self.mode.has_postflop()
            || (self.window_start != 0 && self.parent_digest.is_none())
        {
            return Err(PolicyDecodeError::Invalid("average policy provenance"));
        }
        let last = self
            .interval
            .checked_mul(self.sample_count - 1)
            .and_then(|offset| self.first_boundary.checked_add(offset))
            .ok_or(PolicyDecodeError::Capacity)?;
        let completed = self.first_boundary + (self.completed_samples - 1) * self.interval;
        if completed > source_boundary
            || (completed != last && source_boundary >= completed + self.interval)
        {
            return Err(PolicyDecodeError::Invalid(
                "average policy completed boundary",
            ));
        }
        Ok(())
    }

    pub fn write(&self, writer: &mut dyn Write) -> Result<(), PolicyDecodeError> {
        writer.write_all(&[self.mode.code()])?;
        writer.write_all(&self.mode.street_codes())?;
        for value in [
            self.window_start,
            self.warmup_end,
            self.first_boundary,
            self.interval,
            self.sample_count,
            self.completed_samples,
        ] {
            writer.write_all(&value.to_le_bytes())?;
        }
        for digest in [
            self.parent_digest,
            self.preflop_digest,
            self.postflop_digest,
        ] {
            writer.write_all(&[u8::from(digest.is_some())])?;
            if let Some(digest) = digest {
                writer.write_all(&digest)?;
            }
        }
        Ok(())
    }

    pub fn read(reader: &mut impl Read, boundary: u64) -> Result<Self, PolicyDecodeError> {
        let mode = match read_byte(reader)? {
            1 => AveragePolicyMode::PreflopOnly,
            2 => AveragePolicyMode::PostflopOnly,
            3 => AveragePolicyMode::Combined,
            _ => return Err(PolicyDecodeError::Invalid("average policy mode")),
        };
        let mut streets = [0; 4];
        reader.read_exact(&mut streets)?;
        if streets != mode.street_codes() {
            return Err(PolicyDecodeError::Invalid("average policy street sources"));
        }
        let result = Self {
            mode,
            window_start: read_u64(reader)?,
            warmup_end: read_u64(reader)?,
            first_boundary: read_u64(reader)?,
            interval: read_u64(reader)?,
            sample_count: read_u64(reader)?,
            completed_samples: read_u64(reader)?,
            parent_digest: read_optional_digest(reader)?,
            preflop_digest: read_optional_digest(reader)?,
            postflop_digest: read_optional_digest(reader)?,
        };
        result.validate(boundary)?;
        Ok(result)
    }
}

fn read_byte(reader: &mut impl Read) -> Result<u8, PolicyDecodeError> {
    let mut byte = [0];
    reader.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn read_optional_digest(reader: &mut impl Read) -> Result<Option<[u8; 32]>, PolicyDecodeError> {
    match read_byte(reader)? {
        0 => Ok(None),
        1 => {
            let mut digest = [0; 32];
            reader.read_exact(&mut digest)?;
            Ok(Some(digest))
        }
        _ => Err(PolicyDecodeError::Invalid("average policy digest presence")),
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PolicyRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub probabilities: Vec<f32>,
    pub undefined_average: bool,
}

impl PolicyRow {
    pub fn lookup_category(&self) -> LookupCategory {
        if self.undefined_average {
            LookupCategory::UndefinedAverage
        } else {
            LookupCategory::Exact
        }
    }
}

pub fn read_undefined(
    reader: &mut impl Read,
    key: &DecisionKey,
    probabilities: &[f32],
    mode: AveragePolicyMode,
) -> Result<bool, PolicyDecodeError> {
    match read_byte(reader)? {
        0 => Ok(false),
        1 if mode.has_preflop()
            && key.street == Street::Preflop
            && probabilities
                .iter()
                .all(|p| p.to_bits() == (1.0_f32 / probabilities.len() as f32).to_bits()) =>
        {
            Ok(true)
        }
        _ => Err(PolicyDecodeError::Invalid(
            "undefined-average row marker or fallback",
        )),
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum LookupCategory {
    Exact,
    UnseenHistory,
    UnseenBucket,
    UndefinedAverage,
    Forced,
}
struct HashReader<R> {
    inner: R,
    hasher: blake3::Hasher,
    position: u64,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(bytes)?;
        self.hasher.update(&bytes[..read]);
        self.position = self
            .position
            .checked_add(read as u64)
            .ok_or_else(|| io::Error::other("policy offset overflow"))?;
        Ok(read)
    }
}

pub fn read_u64(reader: &mut impl Read) -> Result<u64, PolicyDecodeError> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

pub fn read_u32(reader: &mut impl Read) -> Result<u32, PolicyDecodeError> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

pub fn validate_probability_row(row: &[f32]) -> Result<(), PolicyDecodeError> {
    let sum: f64 = row.iter().map(|&p| f64::from(p)).sum();
    if !(2..=MAX_MENU_WIDTH).contains(&row.len())
        || row
            .iter()
            .any(|p| !p.is_finite() || !(0.0..=1.0).contains(p))
        || (sum - 1.0).abs() > POLICY_MASS_TOLERANCE
    {
        return Err(PolicyDecodeError::Invalid(
            "probability width, mass or value",
        ));
    }
    Ok(())
}
pub fn reference_rules() -> Result<ValidatedRules, PolicyDecodeError> {
    Ok(RawRules {
        schema: 1,
        id: "sixmax-v1".into(),
        seats: Seat::ORDER,
        stack_chips: 10_000,
        small_blind: 50,
        big_blind: 100,
        ante: 0,
        rake: 0,
    }
    .validate()?)
}

pub fn supported_buckets(buckets: [u16; 3]) -> Result<[u16; 3], PolicyDecodeError> {
    if buckets != [4; 3] && buckets != [12; 3] {
        return Err(PolicyDecodeError::Invalid(
            "unsupported trainer bucket profile",
        ));
    }
    Ok(buckets)
}

pub fn validate_key(
    key: &DecisionKey,
    max_path: usize,
    buckets: [u16; 3],
) -> Result<(), PolicyDecodeError> {
    if key.path.len() > max_path
        || key.bucket
            >= if key.street == Street::Preflop {
                169
            } else {
                buckets[street_index(key.street) - 1]
            }
    {
        return Err(PolicyDecodeError::Invalid("invalid key length or bucket"));
    }
    let mut street = Street::Preflop;
    for edge in &key.path {
        match *edge {
            PathEdge::ActionOrdinal(index) if usize::from(index) < MAX_MENU_WIDTH => {}
            PathEdge::Street(next) if street.next() == Some(next) => street = next,
            _ => return Err(PolicyDecodeError::Invalid("invalid path edge")),
        }
    }
    if street != key.street {
        return Err(PolicyDecodeError::Invalid("path street mismatch"));
    }
    Ok(())
}

pub fn validate_key_and_actions(
    key: &DecisionKey,
    actions: &[Action],
    rules: &ValidatedRules,
    buckets: [u16; 3],
) -> Result<(), PolicyDecodeError> {
    validate_key(key, 244, buckets)?;
    let menu = replay_menu(key, rules)?;
    if menu.is_forced() || menu.actions() != actions {
        return Err(PolicyDecodeError::Invalid(
            "regenerated action ordering mismatch",
        ));
    }
    Ok(())
}

/// The exact replayed decision for a validated public history.
pub fn replay_menu(
    key: &DecisionKey,
    rules: &ValidatedRules,
) -> Result<DecisionMenu, PolicyDecodeError> {
    let state = replay_state(key, rules)?;
    Ok(MenuId::SmallV1.generate(&state, key.actor)?)
}

/// Recover the board-independent public betting state for diagnostics.
pub fn replay_state(
    key: &DecisionKey,
    rules: &ValidatedRules,
) -> Result<PublicState, PolicyDecodeError> {
    let context = HandContext::new("reference-key-replay", deal(17, 0))?;
    let mut state = PublicState::with_context(rules, &context)?;
    for edge in &key.path {
        match (*edge, &state.snapshot().phase) {
            (PathEdge::ActionOrdinal(index), Phase::Betting { actor }) => {
                let menu = MenuId::SmallV1.generate(&state, *actor)?;
                let action = *menu
                    .actions()
                    .get(usize::from(index))
                    .ok_or(PolicyDecodeError::Invalid("invalid path ordinal"))?;
                state = apply(&state, *actor, action)?;
            }
            (PathEdge::Street(street), Phase::Chance { next_street }) if street == *next_street => {
                state = reveal_next(&state, &context)?;
            }
            _ => return Err(PolicyDecodeError::Invalid("path is not replayable")),
        }
    }
    if state.snapshot().street != key.street || state.snapshot().phase.actor() != Some(key.actor) {
        return Err(PolicyDecodeError::Invalid(
            "path decision identity mismatch",
        ));
    }
    Ok(state)
}

fn read_array<const N: usize>(reader: &mut impl Read) -> Result<[u8; N], PolicyDecodeError> {
    let mut buffer = [0; N];
    reader.read_exact(&mut buffer)?;
    Ok(buffer)
}

fn write_u64(writer: &mut impl Write, value: u64) -> Result<(), PolicyDecodeError> {
    writer.write_all(&value.to_le_bytes())?;
    Ok(())
}

fn street_id(street: Street) -> u8 {
    match street {
        Street::Preflop => 0,
        Street::Flop => 1,
        Street::Turn => 2,
        Street::River => 3,
    }
}

fn read_street(id: u8) -> Result<Street, PolicyDecodeError> {
    match id {
        0 => Ok(Street::Preflop),
        1 => Ok(Street::Flop),
        2 => Ok(Street::Turn),
        3 => Ok(Street::River),
        _ => Err(PolicyDecodeError::Invalid("invalid street")),
    }
}

pub fn write_identity(
    writer: &mut impl Write,
    value: &RunIdentity,
) -> Result<(), PolicyDecodeError> {
    for fingerprint in [
        &value.experiment,
        &value.rules,
        &value.menu,
        &value.artifact,
    ] {
        writer.write_all(fingerprint)?;
    }
    write_u64(writer, value.seed)?;
    write_u64(writer, value.stop_after_passes)
}

pub fn read_identity(reader: &mut impl Read) -> Result<RunIdentity, PolicyDecodeError> {
    Ok(RunIdentity {
        experiment: read_array(reader)?,
        rules: read_array(reader)?,
        menu: read_array(reader)?,
        artifact: read_array(reader)?,
        seed: read_u64(reader)?,
        stop_after_passes: read_u64(reader)?,
    })
}

pub fn write_key(writer: &mut impl Write, key: &DecisionKey) -> Result<(), PolicyDecodeError> {
    let count =
        u16::try_from(key.path.len()).map_err(|_| PolicyDecodeError::Invalid("path too long"))?;
    writer.write_all(&count.to_le_bytes())?;
    for token in &key.path {
        let bytes = match *token {
            PathEdge::ActionOrdinal(ordinal) => [0, ordinal],
            PathEdge::Street(street) => [1, street_id(street)],
        };
        writer.write_all(&bytes)?;
    }
    writer.write_all(&[street_id(key.street), key.actor.index() as u8])?;
    writer.write_all(&key.bucket.to_le_bytes())?;
    Ok(())
}

pub fn read_key(
    reader: &mut impl Read,
    max_path: usize,
    buckets: [u16; 3],
) -> Result<DecisionKey, PolicyDecodeError> {
    let count = usize::from(u16::from_le_bytes(read_array(reader)?));
    if count > max_path {
        return Err(PolicyDecodeError::Invalid("path exceeds limit"));
    }
    let mut path = Vec::new();
    path.try_reserve_exact(count)
        .map_err(|_| PolicyDecodeError::Capacity)?;
    for _ in 0..count {
        let [tag, value] = read_array(reader)?;
        path.push(match tag {
            0 if usize::from(value) < MAX_MENU_WIDTH => PathEdge::ActionOrdinal(value),
            1 => PathEdge::Street(read_street(value)?),
            _ => return Err(PolicyDecodeError::Invalid("invalid path token")),
        });
    }
    let [street, actor] = read_array(reader)?;
    let key = DecisionKey {
        path,
        street: read_street(street)?,
        actor: *Seat::ORDER
            .get(usize::from(actor))
            .ok_or(PolicyDecodeError::Invalid("invalid actor"))?,
        bucket: u16::from_le_bytes(read_array(reader)?),
    };
    validate_key(&key, max_path, buckets)?;
    Ok(key)
}

pub fn write_actions(writer: &mut impl Write, actions: &[Action]) -> Result<(), PolicyDecodeError> {
    let width =
        u8::try_from(actions.len()).map_err(|_| PolicyDecodeError::Invalid("action width"))?;
    if !(2..=MAX_MENU_WIDTH).contains(&usize::from(width)) {
        return Err(PolicyDecodeError::Invalid("action width"));
    }
    writer.write_all(&[width])?;
    for action in actions {
        let (tag, amount) = match *action {
            Action::Fold => (0, 0),
            Action::Check => (1, 0),
            Action::Call => (2, 0),
            Action::RaiseTo(chips) => (3, chips.get()),
        };
        writer.write_all(&[tag])?;
        write_u64(writer, amount)?;
    }
    Ok(())
}

pub fn read_actions(reader: &mut impl Read) -> Result<Vec<Action>, PolicyDecodeError> {
    let width = usize::from(read_array::<1>(reader)?[0]);
    if !(2..=MAX_MENU_WIDTH).contains(&width) {
        return Err(PolicyDecodeError::Invalid("action width"));
    }
    let mut actions = Vec::new();
    actions
        .try_reserve_exact(width)
        .map_err(|_| PolicyDecodeError::Capacity)?;
    for _ in 0..width {
        let [tag] = read_array(reader)?;
        let amount = read_u64(reader)?;
        actions.push(match (tag, amount) {
            (0, 0) => Action::Fold,
            (1, 0) => Action::Check,
            (2, 0) => Action::Call,
            (3, 1..=10_000) => Action::RaiseTo(Chips::new(amount)),
            _ => return Err(PolicyDecodeError::Invalid("invalid action tag or total")),
        });
    }
    Ok(actions)
}

/// Normalize with one common binary64 sum in canonical action order.
pub fn normalize_probabilities(row: &[f32]) -> Result<Vec<f64>, PolicyDecodeError> {
    if row.len() == 1 && row[0] == 1.0 {
        return Ok(vec![1.0]);
    }
    validate_probability_row(row)?;
    let sum: f64 = row.iter().map(|&value| f64::from(value)).sum();
    Ok(row.iter().map(|&value| f64::from(value) / sum).collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceMetadata {
    pub identity: RunIdentity,
    pub source_boundary: u64,
    pub regret_format: RegretFormat,
    pub averaging: Option<AveragePolicyProvenance>,
    pub rows: u64,
    pub rows_by_street: [u64; 4],
    pub policy_digest: String,
}

impl SourceMetadata {
    pub fn street_policy_ids(&self) -> [&'static str; 4] {
        self.averaging
            .as_ref()
            .map_or([CURRENT_POLICY_ID; 4], |source| {
                source.mode.street_policy_ids()
            })
    }
}

/// Decode the legacy header. Full source verification also checks every row
/// and the checksum prior to publishing any derived policy.
pub fn read_header(reader: &mut impl Read) -> Result<SourceMetadata, PolicyDecodeError> {
    let mut magic = [0; 8];
    reader.read_exact(&mut magic)?;
    let averaged = &magic == AVERAGED_MAGIC;
    if averaged {
        let mut contract = [0; AVERAGED_CONTRACT.len()];
        reader.read_exact(&mut contract)?;
        if contract != AVERAGED_CONTRACT {
            return Err(PolicyDecodeError::Incompatible("average policy convention"));
        }
    } else {
        if &magic != MAGIC
            && &magic != INTEGER_MAGIC
            && &magic != F32_STORAGE_MAGIC
            && &magic != R2_STORAGE_MAGIC
        {
            return Err(PolicyDecodeError::Invalid("policy file kind or version"));
        }
        let mut contract = [0; CONTRACT.len()];
        reader.read_exact(&mut contract)?;
        if contract != CONTRACT {
            return Err(PolicyDecodeError::Incompatible("policy convention"));
        }
    }
    let regret_format = if &magic == INTEGER_MAGIC {
        let mut provenance = [0; INTEGER_PROVENANCE.len()];
        reader.read_exact(&mut provenance)?;
        if provenance != INTEGER_PROVENANCE {
            return Err(PolicyDecodeError::Incompatible(
                "integer numeric provenance",
            ));
        }
        let format = RegretFormat::I32 {
            units_per_chip: read_u32(reader)?,
        };
        format.validate()?;
        format
    } else if &magic == F32_STORAGE_MAGIC {
        let mut provenance = [0; F32_STORAGE_PROVENANCE.len()];
        reader.read_exact(&mut provenance)?;
        if provenance != F32_STORAGE_PROVENANCE {
            return Err(PolicyDecodeError::Incompatible("f32 storage provenance"));
        }
        RegretFormat::F32
    } else if &magic == R2_STORAGE_MAGIC {
        let mut provenance = [0; R2_STORAGE_PROVENANCE.len()];
        reader.read_exact(&mut provenance)?;
        if provenance != R2_STORAGE_PROVENANCE {
            return Err(PolicyDecodeError::Incompatible("R2 storage provenance"));
        }
        RegretFormat::DiscountedF64
    } else {
        RegretFormat::F64
    };
    let identity = read_identity(reader)?;
    let source_boundary = read_u64(reader)?;
    if source_boundary > identity.stop_after_passes {
        return Err(PolicyDecodeError::Invalid("source boundary"));
    }
    let averaging = if averaged {
        Some(AveragePolicyProvenance::read(reader, source_boundary)?)
    } else {
        None
    };
    let rows = read_u64(reader)?;
    let mut counts = [0; 4];
    for n in &mut counts {
        *n = read_u64(reader)?;
    }
    if counts
        .into_iter()
        .try_fold(0_u64, |sum, n| sum.checked_add(n))
        != Some(rows)
    {
        return Err(PolicyDecodeError::Invalid("per-street row counts"));
    }
    Ok(SourceMetadata {
        identity,
        source_boundary,
        regret_format,
        averaging,
        rows,
        rows_by_street: counts,
        policy_digest: String::new(),
    })
}

/// A raw canonical policy row; probability bits are preserved.
pub fn read_policy_row(
    reader: &mut impl Read,
    max_path: usize,
    buckets: [u16; 3],
    averaging: Option<&AveragePolicyProvenance>,
) -> Result<PolicyRow, PolicyDecodeError> {
    let key = read_key(reader, max_path, buckets)?;
    let actions = read_actions(reader)?;
    let mut probabilities = Vec::new();
    probabilities
        .try_reserve_exact(actions.len())
        .map_err(|_| PolicyDecodeError::Capacity)?;
    for _ in &actions {
        probabilities.push(f32::from_bits(read_u32(reader)?));
    }
    validate_probability_row(&probabilities)?;
    let undefined_average = match averaging {
        Some(provenance) => read_undefined(reader, &key, &probabilities, provenance.mode)?,
        None => false,
    };
    Ok(PolicyRow {
        key,
        actions,
        probabilities,
        undefined_average,
    })
}

#[derive(Clone, Copy, Debug)]
pub struct SourceLimits {
    pub max_file_bytes: u64,
    pub max_rows: u64,
    pub max_slots: u64,
    pub max_path: usize,
    pub scratch_bytes: usize,
}

/// Read one committed immutable source, visiting bounded rows in canonical order.
/// The visitor must stage its effects until this function returns successfully.
pub fn read_source(
    path: &Path,
    buckets: [u16; 3],
    limits: SourceLimits,
    mut visit: impl FnMut(&PolicyRow) -> Result<(), PolicyDecodeError>,
) -> Result<SourceMetadata, PolicyDecodeError> {
    supported_buckets(buckets)?;
    if limits.max_path == 0
        || limits.max_path > 244
        || limits.max_rows == 0
        || limits.max_slots == 0
    {
        return Err(PolicyDecodeError::Invalid("source limits"));
    }
    // The replay keeps a live state and its cloned transition, with geometric
    // history capacity and independently allocated revealed board vectors.
    let row_charge = size_of::<PolicyRow>()
        + limits.max_path * size_of::<PathEdge>()
        + MAX_MENU_WIDTH * (size_of::<Action>() + size_of::<f32>());
    let replay_charge = 4096
        + 4 * limits.max_path
            * (size_of::<PublicEvent>() + 5 * size_of::<Card>() + size_of::<PathEdge>());
    if limits.scratch_bytes < 8192 + 2 * row_charge + replay_charge {
        return Err(PolicyDecodeError::Capacity);
    }
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(PolicyDecodeError::Invalid("policy must be a regular file"));
    }
    if metadata.len() > limits.max_file_bytes {
        return Err(PolicyDecodeError::Capacity);
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() || opened.len() != metadata.len() {
        return Err(PolicyDecodeError::Invalid("policy changed before opening"));
    }
    let mut reader = HashReader {
        inner: BufReader::with_capacity(8192, file.take(metadata.len().saturating_add(1))),
        hasher: blake3::Hasher::new(),
        position: 0,
    };
    let mut source = read_header(&mut reader)?;
    let rules = reference_rules()?;
    if source.identity.stop_after_passes == 0 {
        return Err(PolicyDecodeError::Invalid("source schedule"));
    }
    if source.identity.rules != *rules.fingerprint().as_bytes()
        || source.identity.menu != *MenuId::SmallV1.digest().as_bytes()
    {
        return Err(PolicyDecodeError::Incompatible("rules or menu identity"));
    }
    if source.rows > limits.max_rows {
        return Err(PolicyDecodeError::Capacity);
    }
    let mut previous: Option<PolicyRow> = None;
    let mut counts = [0_u64; 4];
    let mut slots = 0_u64;
    for _ in 0..source.rows {
        let row = read_policy_row(
            &mut reader,
            limits.max_path,
            buckets,
            source.averaging.as_ref(),
        )?;
        if previous.as_ref().is_some_and(|prior| prior.key >= row.key) {
            return Err(PolicyDecodeError::Invalid(
                "duplicate or unsorted policy key",
            ));
        }
        if let Some(prior) = previous.as_ref().filter(|prior| {
            prior.key.path == row.key.path
                && prior.key.street == row.key.street
                && prior.key.actor == row.key.actor
        }) {
            if prior.actions != row.actions {
                return Err(PolicyDecodeError::Incompatible(
                    "different action ordering at one public decision",
                ));
            }
        } else {
            validate_key_and_actions(&row.key, &row.actions, &rules, buckets)?;
        }
        slots = slots
            .checked_add(row.actions.len() as u64)
            .ok_or(PolicyDecodeError::Capacity)?;
        if slots > limits.max_slots {
            return Err(PolicyDecodeError::Capacity);
        }
        counts[street_index(row.key.street)] += 1;
        visit(&row)?;
        previous = Some(row);
    }
    if counts != source.rows_by_street {
        return Err(PolicyDecodeError::Invalid("per-street row counts"));
    }
    let digest = reader.hasher.finalize();
    let mut footer = [0; 32];
    reader.inner.read_exact(&mut footer)?;
    if digest.as_bytes() != &footer {
        return Err(PolicyDecodeError::Invalid("policy checksum mismatch"));
    }
    if reader.inner.read(&mut [0])? != 0 || reader.position.checked_add(32) != Some(metadata.len())
    {
        return Err(PolicyDecodeError::Invalid("trailing policy bytes"));
    }
    source.policy_digest = digest.to_hex().to_string();
    Ok(source)
}
