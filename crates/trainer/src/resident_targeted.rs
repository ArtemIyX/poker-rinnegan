//! One-time, checkpoint-bound targeting state and committed decision provenance.
use super::*;
use crate::targeted::{TargetTrie, Targeting, Telemetry};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
};

pub const TARGETED_STATE_MAX_BYTES: usize = 16 << 20;
const MAX_PROVENANCE_ROWS: usize = 65_536;
const CONTRACT: &str =
    "targeted-prefix-v1/alpha-0.20/depth-8/high53-grid/rinnegan-stream-v1/adjacent-pair-v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkIdentity {
    pub domain: String,
    pub parent_logical_digest: String,
    pub parent_manifest_digest: String,
    #[serde(default)]
    pub predecessor_manifest_digest: Option<String>,
    pub activation_pass: u64,
    pub selection_digest: String,
    pub paths: Vec<Vec<PathEdge>>,
    pub treatment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_receipt: Option<Value>,
}

impl ForkIdentity {
    fn build(&self) -> Result<Targeting, TrainError> {
        let hash_valid = |hash: &str| blake3::Hash::from_hex(hash).is_ok();
        if !hash_valid(&self.parent_logical_digest)
            || !hash_valid(&self.parent_manifest_digest)
            || self
                .predecessor_manifest_digest
                .as_deref()
                .is_some_and(|hash| !hash_valid(hash))
            || self.activation_pass == 0
        {
            return Err(TrainError::Invalid("targeted fork identity"));
        }
        let trie = TargetTrie::new(self.paths.clone())?;
        if trie.digest()? != self.selection_digest {
            return Err(TrainError::Invalid("targeted selection digest"));
        }
        Ok(Targeting {
            trie,
            treatment: self.treatment,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub contributions: u64,
    pub nonzero_contributions: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitCounts {
    pub contributions: u64,
    pub nonzero_contributions: u64,
    pub reduced_rows: u64,
    pub new_rows: u64,
}
impl CommitCounts {
    fn record(&mut self, nonzero: bool, reduced: bool, new_row: bool) -> Result<(), TrainError> {
        for (total, increment) in [
            (&mut self.contributions, 1),
            (&mut self.nonzero_contributions, u64::from(nonzero)),
            (&mut self.reduced_rows, u64::from(reduced)),
            (&mut self.new_rows, u64::from(new_row)),
        ] {
            *total = total
                .checked_add(increment)
                .ok_or(TrainError::Numeric("targeted committed count"))?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TargetedCheckpoint {
    contract: String,
    pub(super) identity: ForkIdentity,
    initial_counters: RunCounters,
    initial_rows: usize,
    pub(super) telemetry: Telemetry,
    pub(super) provenance: Vec<ProvenanceRow>,
    committed_branches: Vec<[[CommitCounts; 4]; 6]>,
    committed_pooled: [[CommitCounts; 4]; 6],
    // Ordered actual full-deal digests, starting at identity.activation_pass.
    deal_digests: Vec<String>,
}

pub(super) struct TargetedRun {
    pub(super) targeting: Targeting,
    pub(super) checkpoint: TargetedCheckpoint,
}

impl TargetedRun {
    fn validate_checkpoint(&self, run: &ResidentRun) -> Result<(), TrainError> {
        let cp = &self.checkpoint;
        if cp.contract != CONTRACT
            || run.next_pass() < cp.identity.activation_pass
            || !cp
                .identity
                .activation_pass
                .is_multiple_of(run.epoch_passes())
            || !run.is_r1()
            || !run.variant.is_r1()
            || run.regret_format() != RegretFormat::F64
            || cp.initial_rows.checked_add(cp.provenance.len()) != Some(run.store.row_count())
            || cp.committed_branches.len() != cp.identity.paths.len()
            || cp.deal_digests.len() as u64 != run.next_pass() - cp.identity.activation_pass
            || cp.deal_digests.len() > 12_000
            || cp.provenance.len() > MAX_PROVENANCE_ROWS
            || cp
                .provenance
                .windows(2)
                .any(|pair| pair[0].key >= pair[1].key)
        {
            return Err(TrainError::Invalid("targeted checkpoint state"));
        }
        cp.telemetry.validate(&self.targeting)?;
        for (offset, hash) in cp.deal_digests.iter().enumerate() {
            let pass = cp.identity.activation_pass + offset as u64;
            if blake3::hash(&deal(run.identity.seed, pass).canonical_bytes())
                .to_hex()
                .as_str()
                != hash
            {
                return Err(TrainError::Invalid("targeted committed chance deal digest"));
            }
        }
        let work = self.work(run.counters)?;
        let initial_rows = cp
            .initial_counters
            .streets
            .iter()
            .try_fold(0u64, |sum, counters| {
                sum.checked_add(counters.new_rows)
                    .ok_or(TrainError::Numeric("targeted initial row count"))
            })?;
        if usize::try_from(initial_rows).ok() != Some(cp.initial_rows) {
            return Err(TrainError::Invalid("targeted initial row counters"));
        }
        let mut pooled_rows = [[0u64; 4]; 6];
        let mut branch_rows = vec![[[0u64; 4]; 6]; cp.identity.paths.len()];
        for count in cp
            .committed_pooled
            .iter()
            .flatten()
            .chain(cp.committed_branches.iter().flatten().flatten())
        {
            if count.nonzero_contributions > count.contributions
                || count.reduced_rows > count.contributions
                || count.new_rows > count.reduced_rows
                || count.contributions > work
            {
                return Err(TrainError::Invalid("targeted committed count"));
            }
        }
        let mut contributions = 0u64;
        for row in &cp.provenance {
            if row.contributions == 0
                || row.nonzero_contributions > row.contributions
                || run
                    .store
                    .read_typed(
                        &to_key(&row.key),
                        &row.actions
                            .iter()
                            .copied()
                            .map(action_token)
                            .collect::<Vec<_>>(),
                    )?
                    .is_none()
            {
                return Err(TrainError::Invalid("targeted provenance row"));
            }
            let selected = self.targeting.trie.completed_branches(&row.key.path);
            let logical = to_key(&row.key);
            let actor = usize::from(logical.actor);
            let street = usize::from(logical.street);
            if selected != 0 {
                pooled_rows[actor][street] += 1;
                for (i, branch) in branch_rows.iter_mut().enumerate() {
                    if selected & (1u32 << i) != 0 {
                        branch[actor][street] += 1;
                    }
                }
            }
            contributions = contributions
                .checked_add(row.contributions)
                .ok_or(TrainError::Numeric("targeted provenance count"))?;
        }
        if pooled_rows.iter().flatten().copied().ne(cp
            .committed_pooled
            .iter()
            .flatten()
            .map(|count| count.new_rows))
            || branch_rows.iter().flatten().flatten().copied().ne(cp
                .committed_branches
                .iter()
                .flatten()
                .flatten()
                .map(|count| count.new_rows))
            || contributions > work
            || self.bytes() > TARGETED_STATE_MAX_BYTES
        {
            return Err(TrainError::Invalid("targeted provenance or work bound"));
        }
        Ok(())
    }

    pub(super) fn restore(
        cp: TargetedCheckpoint,
        run: &ResidentRun,
        rules: &ValidatedRules,
    ) -> Result<Self, TrainError> {
        let targeting = cp.identity.build()?;
        targeting.trie.validate_rules(rules)?;
        let state = Self {
            targeting,
            checkpoint: cp,
        };
        state.validate_checkpoint(run)?;
        Ok(state)
    }

    pub(super) fn work(&self, counters: RunCounters) -> Result<u64, TrainError> {
        let before = self.checkpoint.initial_counters;
        counters
            .streets
            .iter()
            .zip(before.streets)
            .try_fold(0u64, |sum, (after, before)| {
                sum.checked_add(
                    after
                        .action_slots
                        .checked_sub(before.action_slots)
                        .ok_or(TrainError::Invalid("targeted work counter regression"))?,
                )
                .ok_or(TrainError::Numeric("targeted work counter"))
            })
    }

    pub(super) fn bytes(&self) -> usize {
        checkpoint_bytes(&self.checkpoint).saturating_add(self.targeting.trie.bytes())
    }

    pub(super) fn stage(
        &self,
        store: &ResidentStore,
        updates: &[Update],
        telemetry: &Telemetry,
        deal_digests: &[String],
        other_available: usize,
    ) -> Result<TargetedCheckpoint, TrainError> {
        // Admit the two concurrently retained states and transient map before cloning.
        capacity(
            "targeted provenance scratch",
            self.bytes().saturating_mul(4),
            other_available,
        )?;
        let mut cp = self.checkpoint.clone();
        let passes = cp
            .deal_digests
            .len()
            .checked_add(deal_digests.len())
            .ok_or(TrainError::Limit("targeted chance receipt count"))?;
        if passes > 12_000
            || deal_digests.len() != epoch::EPOCH_PASSES as usize
            || deal_digests
                .iter()
                .any(|digest| blake3::Hash::from_hex(digest).is_err())
        {
            return Err(TrainError::Invalid("targeted chance receipt boundary"));
        }
        capacity(
            "targeted chance receipt",
            self.bytes()
                .saturating_mul(4)
                .saturating_add(deal_digests.len() * (size_of::<String>() + 64)),
            other_available,
        )?;
        cp.deal_digests.extend_from_slice(deal_digests);
        cp.telemetry.merge(telemetry)?;
        cp.telemetry.validate(&self.targeting)?;
        let mut rows: BTreeMap<_, _> = std::mem::take(&mut cp.provenance)
            .into_iter()
            .map(|row| (row.key.clone(), row))
            .collect();
        let mut estimated = checkpoint_bytes(&cp).saturating_add(self.bytes());
        let mut visited = BTreeSet::new();
        for update in updates {
            let key = from_key(update.key.clone())?;
            let known = rows.contains_key(&key);
            let new_row = !known && store.read_typed(&update.key, &update.actions)?.is_none();
            let mask = self.targeting.trie.completed_branches(&key.path);
            let nonzero = update.deltas.iter().any(|delta| *delta != 0.0);
            if mask != 0 {
                let reduced = !visited.contains(&key);
                if reduced {
                    estimated = estimated
                        .checked_add(256 + key.path.len() * size_of::<PathEdge>())
                        .ok_or(TrainError::Limit("targeted reduction keys"))?;
                    capacity("targeted reduction keys", estimated, other_available)?;
                    visited.insert(key.clone());
                }
                let actor = usize::from(update.key.actor);
                let street = usize::from(update.key.street);
                cp.committed_pooled[actor][street].record(nonzero, reduced, new_row)?;
                for (i, branch) in cp.committed_branches.iter_mut().enumerate() {
                    if mask & (1u32 << i) != 0 {
                        branch[actor][street].record(nonzero, reduced, new_row)?;
                    }
                }
            }
            if !known {
                if !new_row {
                    continue;
                }
                if rows.len() >= MAX_PROVENANCE_ROWS {
                    return Err(TrainError::Limit("targeted provenance row capacity"));
                }
                let row = ProvenanceRow {
                    key: key.clone(),
                    actions: actions_from_tokens(&update.actions)?,
                    contributions: 0,
                    nonzero_contributions: 0,
                };
                estimated = estimated
                    .checked_add(row_bytes(&row).saturating_mul(2))
                    .ok_or(TrainError::Limit("targeted provenance memory"))?;
                capacity("targeted provenance scratch", estimated, other_available)?;
                rows.insert(key.clone(), row);
            }
            let row = rows.get_mut(&key).expect("provenance inserted");
            if row
                .actions
                .iter()
                .copied()
                .map(action_token)
                .ne(update.actions.iter().copied())
            {
                return Err(TrainError::Invalid("targeted provenance action layout"));
            }
            row.contributions = row
                .contributions
                .checked_add(1)
                .ok_or(TrainError::Numeric("targeted contribution count"))?;
            if nonzero {
                row.nonzero_contributions = row
                    .nonzero_contributions
                    .checked_add(1)
                    .ok_or(TrainError::Numeric("targeted contribution count"))?;
            }
        }
        cp.provenance = rows.into_values().collect();
        capacity(
            "targeted checkpoint state",
            checkpoint_bytes(&cp),
            TARGETED_STATE_MAX_BYTES,
        )?;
        payload_bytes(&cp)?;
        Ok(cp)
    }
}

struct CountWriter(usize);
impl Write for CountWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .filter(|size| *size <= TARGETED_STATE_MAX_BYTES)
            .ok_or_else(|| io::Error::other("targeted state serialization limit"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn payload_bytes(checkpoint: &TargetedCheckpoint) -> Result<usize, TrainError> {
    let mut counter = CountWriter(0);
    serde_json::to_writer(&mut counter, checkpoint)?;
    Ok(counter.0)
}

fn row_bytes(row: &ProvenanceRow) -> usize {
    size_of::<ProvenanceRow>() + 512 + row.key.path.capacity() * 128 + row.actions.capacity() * 128
}

fn checkpoint_bytes(cp: &TargetedCheckpoint) -> usize {
    size_of::<TargetedCheckpoint>()
        .saturating_add(cp.deal_digests.capacity() * (size_of::<String>() + 64))
        .saturating_add(cp.telemetry.bytes())
        .saturating_add(cp.committed_branches.capacity() * size_of::<[[CommitCounts; 4]; 6]>())
        .saturating_add(
            cp.identity
                .paths
                .iter()
                .map(|path| size_of::<Vec<PathEdge>>() + path.capacity() * size_of::<PathEdge>())
                .sum::<usize>(),
        )
        .saturating_add(cp.provenance.iter().map(row_bytes).sum::<usize>())
}

impl ResidentRun {
    /// Activate once from a verified parent. The caller verifies the exact
    /// checkpoint manifest and predecessor identities before invoking this.
    pub fn activate_targeted_fork(
        &mut self,
        identity: ForkIdentity,
        rules: &ValidatedRules,
    ) -> Result<(), TrainError> {
        if self.targeted.is_some()
            || !self.is_r1()
            || !self.variant.is_r1()
            || self.regret_format() != RegretFormat::F64
            || self.next_pass() != identity.activation_pass
            || self.logical_digest()? != identity.parent_logical_digest
            || self.epoch_passes() != epoch::EPOCH_PASSES
        {
            return Err(TrainError::Invalid(
                "targeted fork parent or repeated activation",
            ));
        }
        // The measured local12 study is admitted only by the frozen actual-parent
        // protocol. Its independent trigger receipt is required before activation.
        match (identity.domain.as_str(), self.buckets()) {
            ("m19-targeted-micro-fixture-v1", [4, 4, 4]) if identity.trigger_receipt.is_none() => {}
            ("m19-targeted-v1", [12, 12, 12]) => {
                let receipt = identity
                    .trigger_receipt
                    .as_ref()
                    .ok_or(TrainError::Invalid(
                        "actual parent requires a passing frozen trigger receipt",
                    ))?;
                if identity.activation_pass != 1_000_032
                    || identity.parent_logical_digest
                        != "0225a3458eab64fcfeeb61d19341838c64ce87a2cd58052e68699c2feb3825e8"
                    || identity.parent_manifest_digest
                        != "2ce98dd3a5166b0767e75eb7f9e1b749f2cd486ceebd40865bbc1723a5391ee6"
                    || identity.predecessor_manifest_digest.as_deref()
                        != Some("e2a37b657682e5633446852428c7c864f908a697a610a4098fe87546d37731cd")
                    || identity.paths.len() != 32
                    || identity.selection_digest
                        != "48d10566e34f19364793a5393c2f32eadeae1749eddf4ed3cf52f5ac7fd5794b"
                    || receipt["schema"] != "targeted-branch-trigger-v1"
                    || receipt["admitted"] != true
                    || receipt["selection_sha256"]
                        != "050ca0b16d818723840fbd3c4875b4f6b41d3fbbd331f6dbf51c5a21b4f41924"
                    || receipt["selection_digest"] != identity.selection_digest
                    || receipt["parent_logical_digest"] != identity.parent_logical_digest
                    || receipt["counts"]["discovery"]["represented_parent_absent_child"] != 32
                    || receipt["counts"]["discovery"]["child_already_represented"] != 0
                    || receipt["counts"]["discovery"]["earlier_divergence"] != 0
                    || receipt["counts"]["parent"]["represented_parent_absent_child"] != 32
                    || receipt["counts"]["parent"]["child_already_represented"] != 0
                    || receipt["counts"]["parent"]["earlier_divergence"] != 0
                {
                    return Err(TrainError::Invalid(
                        "actual parent trigger receipt mismatch",
                    ));
                }
            }
            _ => return Err(TrainError::Invalid("targeted fork domain or profile")),
        }
        let targeting = identity.build()?;
        targeting.trie.validate_rules(rules)?;
        let mut represented = vec![false; identity.paths.len()];
        let mut children = vec![false; identity.paths.len()];
        self.visit_typed_rows::<TrainError>(|key, _, _| {
            for (i, path) in identity.paths.iter().enumerate() {
                let (_, parent) = path
                    .split_last()
                    .ok_or(TrainError::Invalid("empty selected path"))?;
                if key.path.starts_with(parent) {
                    represented[i] = true;
                }
                if key.path.starts_with(path) {
                    children[i] = true;
                }
            }
            Ok(())
        })?;
        if represented.iter().any(|present| !present) || children.iter().any(|present| *present) {
            return Err(TrainError::Invalid("targeted fork trigger mismatch"));
        }
        let telemetry = Telemetry::new(&targeting.trie)?;
        let count = identity.paths.len();
        let checkpoint = TargetedCheckpoint {
            contract: CONTRACT.into(),
            identity,
            initial_counters: self.counters,
            initial_rows: self.store.row_count(),
            telemetry,
            provenance: Vec::new(),
            committed_branches: vec![[[CommitCounts::default(); 4]; 6]; count],
            committed_pooled: [[CommitCounts::default(); 4]; 6],
            deal_digests: Vec::new(),
        };
        let state = TargetedRun {
            targeting,
            checkpoint,
        };
        capacity(
            "targeted fork memory",
            state.bytes().saturating_mul(4),
            self.resident_limits
                .ledger
                .other
                .saturating_sub(RESIDENT_OTHER_METADATA + RESIDENT_CHECKPOINT_OTHER_SCRATCH),
        )?;
        self.targeted = Some(Box::new(state));
        Ok(())
    }

    pub fn targeted_identity(&self) -> Option<&ForkIdentity> {
        self.targeted
            .as_ref()
            .map(|state| &state.checkpoint.identity)
    }

    pub fn targeted_work(&self) -> Result<Option<u64>, TrainError> {
        self.targeted
            .as_ref()
            .map(|state| state.work(self.counters))
            .transpose()
    }

    pub fn targeted_payload_bytes(&self) -> Result<usize, TrainError> {
        self.targeted
            .as_ref()
            .map_or(Ok(0), |state| payload_bytes(&state.checkpoint))
    }

    pub fn targeted_extra_memory(&self) -> usize {
        self.targeted
            .as_ref()
            .map_or(0, |state| state.bytes().saturating_mul(3))
    }

    pub fn targeted_provenance(&self) -> Option<&[ProvenanceRow]> {
        self.targeted
            .as_ref()
            .map(|state| state.checkpoint.provenance.as_slice())
    }
}
