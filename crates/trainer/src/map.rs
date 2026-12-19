//! Exact full-path reference rows and fallible preparation.
use crate::{TrainError, adapter::validate_key};
use rinnegan_abstraction::MAX_MENU_WIDTH;
use rinnegan_game::{Action, Seat, Street};
use serde::{Deserialize, Serialize};
use std::{cmp::Ordering, collections::BTreeMap, mem::size_of};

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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub actions: Vec<Action>,
    pub regrets: Vec<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLimits {
    pub max_rows: usize,
    pub max_slots: usize,
    pub map_bytes: usize,
    pub scratch_bytes: usize,
    pub cache_bytes: usize,
    pub max_path: usize,
    pub max_nodes: u64,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            max_rows: 65_536,
            max_slots: 262_144,
            map_bytes: 24 << 20,
            scratch_bytes: 8 << 20,
            cache_bytes: 1 << 20,
            max_path: 244,
            max_nodes: 100_000,
        }
    }
}

impl RunLimits {
    pub fn validate(self) -> Result<(), TrainError> {
        if self.max_rows == 0
            || self.max_slots == 0
            || self.map_bytes == 0
            || self.scratch_bytes == 0
            || self.max_path == 0
            || self.max_path > 244
            || self.max_nodes == 0
        {
            return Err(TrainError::Invalid("invalid run limits"));
        }
        Ok(())
    }
}

pub fn validate_row(key: &DecisionKey, row: &Row, max_path: usize) -> Result<(), TrainError> {
    validate_key(key, max_path)?;
    if !(2..=MAX_MENU_WIDTH).contains(&row.actions.len())
        || row.actions.len() != row.regrets.len()
        || row.regrets.iter().any(|r| !r.is_finite())
    {
        return Err(TrainError::Invalid("invalid row width or regrets"));
    }
    for (index, action) in row.actions.iter().enumerate() {
        if row.actions[..index].contains(action) {
            return Err(TrainError::Invalid("duplicate action"));
        }
    }
    Ok(())
}

const NODE_ALLOWANCE: usize = 256;

fn row_category_charge(key: &DecisionKey, row: &Row) -> Result<(usize, usize, usize), TrainError> {
    // Conservatively charge BTreeMap node capacity (including unoccupied
    // positions), Vec headers and per-row allocated path/action/regret storage.
    let path = key
        .path
        .capacity()
        .checked_mul(size_of::<PathEdge>())
        .ok_or(TrainError::Limit("map bytes"))?;
    let actions = row
        .actions
        .capacity()
        .checked_mul(size_of::<Action>())
        .ok_or(TrainError::Limit("map bytes"))?;
    let regrets = row
        .regrets
        .capacity()
        .checked_mul(size_of::<f64>())
        .ok_or(TrainError::Limit("map bytes"))?;
    let index = NODE_ALLOWANCE
        .checked_add(actions)
        .ok_or(TrainError::Limit("index bytes"))?;
    Ok((index, path, regrets))
}

pub fn row_charge(key: &DecisionKey, row: &Row) -> Result<usize, TrainError> {
    let (index, path, regrets) = row_category_charge(key, row)?;
    index
        .checked_add(path)
        .and_then(|n| n.checked_add(regrets))
        .ok_or(TrainError::Limit("map bytes"))
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MapUsage {
    pub rows: usize,
    pub slots: usize,
    pub bytes: usize,
    pub index_bytes: usize,
    pub path_bytes: usize,
    pub payload_bytes: usize,
}

impl MapUsage {
    pub fn add_row(
        &mut self,
        key: &DecisionKey,
        row: &Row,
        limits: RunLimits,
    ) -> Result<(), TrainError> {
        self.rows = self.rows.checked_add(1).ok_or(TrainError::Limit("rows"))?;
        self.slots = self
            .slots
            .checked_add(row.actions.len())
            .ok_or(TrainError::Limit("slots"))?;
        let (index, path, regrets) = row_category_charge(key, row)?;
        let root = if self.rows == 1 { 1024 } else { 0 };
        self.index_bytes = self
            .index_bytes
            .checked_add(index)
            .and_then(|n| n.checked_add(root))
            .ok_or(TrainError::Limit("index bytes"))?;
        self.path_bytes = self
            .path_bytes
            .checked_add(path)
            .ok_or(TrainError::Limit("path bytes"))?;
        self.payload_bytes = self
            .payload_bytes
            .checked_add(regrets)
            .ok_or(TrainError::Limit("payload bytes"))?;
        self.bytes = self
            .index_bytes
            .checked_add(self.path_bytes)
            .and_then(|n| n.checked_add(self.payload_bytes))
            .ok_or(TrainError::Limit("map bytes"))?;
        if self.rows > limits.max_rows
            || self.slots > limits.max_slots
            || self.bytes > limits.map_bytes
            || self.index_bytes > limits.map_bytes / 3
            || self.path_bytes > limits.map_bytes / 3
            || self.payload_bytes > limits.map_bytes / 3
        {
            return Err(TrainError::Limit("map capacity"));
        }
        Ok(())
    }
}

pub fn usage(rows: &BTreeMap<DecisionKey, Row>, limits: RunLimits) -> Result<MapUsage, TrainError> {
    let mut result = MapUsage::default();
    for (key, row) in rows {
        validate_row(key, row, limits.max_path)?;
        result.add_row(key, row, limits)?;
    }
    Ok(result)
}

pub fn policy(
    rows: &BTreeMap<DecisionKey, Row>,
    key: &DecisionKey,
    actions: &[Action],
) -> Result<(Vec<f64>, bool), TrainError> {
    if !(2..=MAX_MENU_WIDTH).contains(&actions.len()) {
        return Err(TrainError::Invalid("decision menu width"));
    }
    if let Some(row) = rows.get(key) {
        if row.actions != actions {
            return Err(TrainError::Invalid("action ordering mismatch"));
        }
        Ok((rinnegan_cfr::full::regret_matching(&row.regrets)?, false))
    } else {
        Ok((vec![1.0 / actions.len() as f64; actions.len()], true))
    }
}

/// A target decision's ordered delta, recorded before publication.
#[derive(Clone, Debug)]
pub struct DeltaRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub deltas: Vec<f64>,
}

pub struct Prepared {
    pub rows: BTreeMap<DecisionKey, Row>,
    pub usage: MapUsage,
    pub new_rows: [u64; 4],
    pub peak_scratch: usize,
}

pub fn prepare(
    rows: &BTreeMap<DecisionKey, Row>,
    updates: &[DeltaRow],
    limits: RunLimits,
    scratch_used: usize,
) -> Result<Prepared, TrainError> {
    let mut reduced: BTreeMap<DecisionKey, Row> = BTreeMap::new();
    let mut result = usage(rows, limits)?;
    let mut new_rows = [0u64; 4];
    let mut peak = scratch_used;
    for change in updates {
        if change.actions.len() != change.deltas.len()
            || change.deltas.iter().any(|x| !x.is_finite())
        {
            return Err(TrainError::Numeric("invalid staged delta"));
        }
        if !reduced.contains_key(&change.key) {
            let existing = rows.get(&change.key);
            let row = Row {
                actions: change.actions.clone(),
                regrets: vec![0.0; change.actions.len()],
            };
            if existing.is_some_and(|old| old.actions != row.actions) {
                return Err(TrainError::Invalid("action ordering mismatch"));
            }
            validate_row(&change.key, &row, limits.max_path)?;
            if row.actions != change.actions {
                return Err(TrainError::Invalid("action ordering mismatch"));
            }
            if existing.is_none() {
                result.add_row(&change.key, &row, limits)?;
                let street = street_index(change.key.street);
                new_rows[street] = new_rows[street]
                    .checked_add(1)
                    .ok_or(TrainError::Numeric("row counter"))?;
            }
            peak = peak
                .checked_add(row_charge(&change.key, &row)?)
                .ok_or(TrainError::Limit("scratch bytes"))?;
            if peak > limits.scratch_bytes {
                return Err(TrainError::Limit("scratch bytes"));
            }
            reduced.insert(change.key.clone(), row);
        }
        let row = reduced
            .get_mut(&change.key)
            .ok_or(TrainError::Invalid("missing prepared row"))?;
        if row.actions != change.actions {
            return Err(TrainError::Invalid("action ordering mismatch"));
        }
        for (regret, delta) in row.regrets.iter_mut().zip(&change.deltas) {
            *regret += delta;
            if !regret.is_finite() {
                return Err(TrainError::Numeric("nonfinite cumulative regret"));
            }
        }
    }
    for (key, row) in &mut reduced {
        if let Some(old) = rows.get(key) {
            for (regret, prior) in row.regrets.iter_mut().zip(&old.regrets) {
                *regret += *prior;
                if !regret.is_finite() {
                    return Err(TrainError::Numeric("nonfinite cumulative regret"));
                }
            }
        }
    }
    Ok(Prepared {
        rows: reduced,
        usage: result,
        new_rows,
        peak_scratch: peak,
    })
}
