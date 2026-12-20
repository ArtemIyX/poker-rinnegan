//! Exact prefix interning with immutable preparation and canonical remapping.
use crate::{HistoryId, MAX_HISTORY_ID, Mixer, StoreError, capacity_error};
use std::{
    mem::size_of,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_DICTIONARY_ID: AtomicU64 = AtomicU64::new(1);

pub const ROOT: HistoryId = 1;

#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Edge {
    Action(u8),
    Street(u8),
}

impl Edge {
    pub fn to_bytes(self) -> [u8; 2] {
        match self {
            Self::Action(v) => [0, v],
            Self::Street(v) => [1, v],
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize)]
pub struct PrefixNode {
    pub parent: HistoryId,
    pub edge: Edge,
}
const ROOT_NODE: PrefixNode = PrefixNode {
    parent: 0,
    edge: Edge::Street(0),
};

#[derive(Clone, Copy, Debug)]
struct Addition {
    node: PrefixNode,
    slot: usize,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Pending {
    node: PrefixNode,
    alias: usize,
}

#[derive(Debug)]
pub struct PrefixPlan {
    instance: u64,
    base_count: usize,
    ids: Vec<HistoryId>,
    additions: Vec<Addition>,
    allocation_bytes: usize,
}
impl PrefixPlan {
    pub fn ids(&self) -> &[HistoryId] {
        &self.ids
    }
    pub fn additions(&self) -> usize {
        self.additions.len()
    }
    /// Peak preparation charge, including sorting/remap workspace.
    pub fn allocation_bytes(&self) -> usize {
        self.allocation_bytes
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct PrefixProbeStats {
    pub probes: u64,
    pub collisions: u64,
    pub max_probes: usize,
}

#[derive(Debug)]
pub struct PrefixDictionary {
    nodes: Vec<PrefixNode>,
    slots: Vec<HistoryId>,
    max_nodes: usize,
    max_depth: usize,
    mixer: Mixer,
    instance: u64,
}

enum Probe {
    Hit(HistoryId),
    Vacant(usize),
    Exhausted,
}

fn reserved<T>(count: usize) -> Result<Vec<T>, StoreError> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| StoreError::Allocation)?;
    Ok(result)
}

fn charged(count: usize, stride: usize) -> Result<usize, StoreError> {
    count
        .checked_mul(stride)
        .ok_or(StoreError::Numeric("prefix scratch size"))
}

fn sum(a: usize, b: usize) -> Result<usize, StoreError> {
    a.checked_add(b)
        .ok_or(StoreError::Numeric("prefix scratch size"))
}

impl PrefixDictionary {
    pub fn new(
        max_nodes: usize,
        slot_count: usize,
        max_depth: usize,
        mixer: Mixer,
    ) -> Result<Self, StoreError> {
        if max_nodes == 0
            || slot_count == 0
            || u64::try_from(slot_count).map_err(|_| StoreError::Invalid("history capacity"))?
                > MAX_HISTORY_ID
            || max_depth == 0
            || max_depth > 244
            || u64::try_from(max_nodes).map_err(|_| StoreError::Invalid("history capacity"))?
                > MAX_HISTORY_ID
        {
            return Err(StoreError::Invalid("invalid prefix capacity or depth"));
        }
        let mut nodes = reserved(max_nodes)?;
        nodes.push(ROOT_NODE);
        let mut slots = reserved(slot_count)?;
        slots.resize(slot_count, 0);
        let instance = NEXT_DICTIONARY_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| StoreError::Numeric("prefix dictionary instance exhausted"))?;
        Ok(Self {
            nodes,
            slots,
            max_nodes,
            max_depth,
            mixer,
            instance,
        })
    }
    pub fn count(&self) -> usize {
        self.nodes.len()
    }
    pub fn max_nodes(&self) -> usize {
        self.max_nodes
    }
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }
    pub fn nodes(&self) -> &[PrefixNode] {
        &self.nodes
    }
    pub fn slots(&self) -> &[HistoryId] {
        &self.slots
    }
    pub fn allocated_bytes(&self) -> usize {
        size_of::<Self>()
            + self.nodes.capacity() * size_of::<PrefixNode>()
            + self.slots.capacity() * size_of::<HistoryId>()
    }
    /// Snapshot of exact committed tuple and placement order.
    pub fn digest(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(b"rinnegan-prefix-v1");
        for value in [
            self.max_nodes,
            self.max_depth,
            self.slots.len(),
            self.nodes.len(),
        ] {
            h.update(&(value as u64).to_le_bytes());
        }
        h.update(&[self.mixer.tag()]);
        for node in &self.nodes {
            h.update(&node.parent.to_le_bytes());
            h.update(&node.edge.to_bytes());
        }
        let mut zero_slots = 0;
        for &slot in &self.slots {
            if slot == 0 {
                zero_slots += 1;
            } else {
                crate::digest_bytes::zeros(&mut h, zero_slots, 8);
                zero_slots = 0;
                h.update(&slot.to_le_bytes());
            }
        }
        crate::digest_bytes::zeros(&mut h, zero_slots, 8);
        *h.finalize().as_bytes()
    }

    fn validate_path(&self, path: &[Edge]) -> Result<(), StoreError> {
        if path.len() > self.max_depth {
            return Err(StoreError::Invalid("prefix depth exceeds bound"));
        }
        let mut street = 0;
        for edge in path {
            match *edge {
                Edge::Action(v) if v < 5 => {}
                Edge::Street(v) if v == street + 1 && v <= 3 => street = v,
                _ => return Err(StoreError::Invalid("invalid prefix edge sequence")),
            }
        }
        Ok(())
    }

    fn node(&self, id: HistoryId) -> Result<PrefixNode, StoreError> {
        let index = usize::try_from(
            id.checked_sub(1)
                .ok_or(StoreError::Invalid("unknown parent"))?,
        )
        .map_err(|_| StoreError::Invalid("unknown parent"))?;
        self.nodes
            .get(index)
            .copied()
            .ok_or(StoreError::Invalid("unknown parent"))
    }

    fn probe(
        &self,
        tuple: PrefixNode,
        additions: &[Addition],
        stats: &mut PrefixProbeStats,
    ) -> Probe {
        let [tag, value] = tuple.edge.to_bytes();
        let tuple_word = tuple.parent | (u64::from(tag) << 48) | (u64::from(value) << 56);
        let start = (self.mixer.mix(tuple_word) % self.slots.len() as u64) as usize;
        let mut slot = start;
        for distance in 1..=self.slots.len() {
            // A path probes at most 244 edges in a table bounded to 48 bits.
            // Hence even a full cycle per edge fits the u64 counters.
            stats.probes += 1;
            stats.max_probes = stats.max_probes.max(distance);
            let id = self.slots[slot];
            if id != 0 {
                if self.nodes[(id - 1) as usize] == tuple {
                    return Probe::Hit(id);
                }
            } else if let Some((index, addition)) = additions
                .iter()
                .enumerate()
                .find(|(_, item)| item.slot == slot)
            {
                if addition.node == tuple {
                    return Probe::Hit((self.nodes.len() + index + 1) as HistoryId);
                }
            } else {
                return Probe::Vacant(slot);
            }
            stats.collisions += 1;
            slot = (slot + 1) % self.slots.len();
        }
        Probe::Exhausted
    }

    pub fn lookup_node(
        &self,
        parent: HistoryId,
        edge: Edge,
    ) -> Result<Option<HistoryId>, StoreError> {
        let mut path = self.expand(parent)?;
        if path.len() == self.max_depth {
            return Err(StoreError::Invalid("prefix depth exceeds bound"));
        }
        path.push(edge);
        self.validate_path(&path)?;
        Ok(
            match self.probe(
                PrefixNode { parent, edge },
                &[],
                &mut PrefixProbeStats::default(),
            ) {
                Probe::Hit(id) => Some(id),
                Probe::Vacant(_) | Probe::Exhausted => None,
            },
        )
    }

    pub fn lookup_path(&self, path: &[Edge]) -> Result<Option<HistoryId>, StoreError> {
        Ok(self.lookup_path_with_stats(path)?.0)
    }

    pub fn lookup_path_with_stats(
        &self,
        path: &[Edge],
    ) -> Result<(Option<HistoryId>, PrefixProbeStats), StoreError> {
        self.validate_path(path)?;
        let mut parent = ROOT;
        let mut stats = PrefixProbeStats::default();
        for &edge in path {
            match self.probe(PrefixNode { parent, edge }, &[], &mut stats) {
                Probe::Hit(id) => parent = id,
                _ => return Ok((None, stats)),
            }
        }
        Ok((Some(parent), stats))
    }

    pub fn expand(&self, mut id: HistoryId) -> Result<Vec<Edge>, StoreError> {
        self.node(id)?;
        let mut path = reserved(self.max_depth)?;
        while id != ROOT {
            if path.len() == self.max_depth {
                return Err(StoreError::Invalid("nonterminating prefix"));
            }
            let node = self.node(id)?;
            if node.parent == 0 || node.parent >= id {
                return Err(StoreError::Invalid("invalid prefix parent"));
            }
            path.push(node.edge);
            id = node.parent;
        }
        path.reverse();
        self.validate_path(&path)?;
        Ok(path)
    }

    /// Expand into caller-owned fixed scratch, with the same validation as the
    /// comparison-only expanding interface.
    pub(crate) fn expand_into<'a>(
        &self,
        mut id: HistoryId,
        path: &'a mut [Edge; 244],
    ) -> Result<&'a [Edge], StoreError> {
        self.node(id)?;
        let mut len = 0;
        while id != ROOT {
            if len == self.max_depth {
                return Err(StoreError::Invalid("nonterminating prefix"));
            }
            let node = self.node(id)?;
            if node.parent == 0 || node.parent >= id {
                return Err(StoreError::Invalid("invalid prefix parent"));
            }
            path[len] = node.edge;
            len += 1;
            id = node.parent;
        }
        let path = &mut path[..len];
        path.reverse();
        self.validate_path(path)?;
        Ok(path)
    }

    /// Probe an already validated parent and edge without expanding the path.
    pub(crate) fn child(&self, parent: HistoryId, edge: Edge) -> Option<HistoryId> {
        match self.probe(
            PrefixNode { parent, edge },
            &[],
            &mut PrefixProbeStats::default(),
        ) {
            Probe::Hit(id) => Some(id),
            _ => None,
        }
    }

    /// Rebuild one parent-first node; no intermediate dictionary is required.
    pub(crate) fn restore_node(
        &mut self,
        id: HistoryId,
        node: PrefixNode,
    ) -> Result<(), StoreError> {
        if id == ROOT {
            return if node == ROOT_NODE {
                Ok(())
            } else {
                Err(StoreError::Invalid("invalid root node"))
            };
        }
        if id != self.nodes.len() as u64 + 1
            || node.parent == 0
            || node.parent >= id
            || self.nodes.len() == self.max_nodes
        {
            return Err(StoreError::Invalid("invalid restored prefix id or parent"));
        }
        let mut scratch = [Edge::Action(0); 244];
        let path = self.expand_into(node.parent, &mut scratch)?;
        if path.len() == self.max_depth {
            return Err(StoreError::Invalid("restored prefix depth"));
        }
        let street = path
            .iter()
            .rev()
            .find_map(|edge| match edge {
                Edge::Street(street) => Some(*street),
                _ => None,
            })
            .unwrap_or(0);
        match node.edge {
            Edge::Action(ordinal) if ordinal < 5 => {}
            Edge::Street(next) if next == street + 1 && next < 4 => {}
            _ => return Err(StoreError::Invalid("restored prefix edge sequence")),
        }
        let slot = match self.probe(node, &[], &mut PrefixProbeStats::default()) {
            Probe::Vacant(slot) => slot,
            Probe::Hit(_) => return Err(StoreError::Invalid("duplicate restored prefix tuple")),
            Probe::Exhausted => return Err(StoreError::Invalid("restored prefix table exhausted")),
        };
        self.nodes.push(node);
        self.slots[slot] = id;
        Ok(())
    }

    /// Input order is an alias order, never the ID assignment order.
    /// New IDs are assigned depth-first by depth level, then sorted by the
    /// resolved parent and edge discriminator/value within that level.
    pub fn prepare_paths(
        &self,
        paths: &[&[Edge]],
        scratch_limit: usize,
    ) -> Result<PrefixPlan, StoreError> {
        let mut max_depth = 0;
        let mut total_edges = 0usize;
        for path in paths {
            self.validate_path(path)?;
            max_depth = max_depth.max(path.len());
            total_edges = sum(total_edges, path.len())?;
        }
        let additions_bound = total_edges.min(self.max_nodes - self.nodes.len());
        let scratch = sum(
            sum(
                charged(paths.len(), size_of::<HistoryId>())?,
                charged(paths.len(), size_of::<Pending>())?,
            )?,
            sum(
                charged(additions_bound, size_of::<Addition>())?,
                size_of::<PrefixPlan>() + size_of::<Vec<Pending>>(),
            )?,
        )?;
        if scratch > scratch_limit {
            return Err(capacity_error("merge", scratch, scratch_limit));
        }
        let mut ids = reserved(paths.len())?;
        ids.resize(paths.len(), ROOT);
        let mut pending = reserved(paths.len())?;
        let mut additions = reserved(additions_bound)?;
        let allocated = sum(
            sum(
                charged(ids.capacity(), size_of::<HistoryId>())?,
                charged(pending.capacity(), size_of::<Pending>())?,
            )?,
            sum(
                charged(additions.capacity(), size_of::<Addition>())?,
                size_of::<PrefixPlan>() + size_of::<Vec<Pending>>(),
            )?,
        )?;
        if allocated > scratch_limit {
            return Err(capacity_error("merge", allocated, scratch_limit));
        }
        for depth in 0..max_depth {
            pending.clear();
            for (alias, path) in paths.iter().enumerate() {
                if let Some(&edge) = path.get(depth) {
                    pending.push(Pending {
                        node: PrefixNode {
                            parent: ids[alias],
                            edge,
                        },
                        alias,
                    });
                }
            }
            pending.sort_unstable();
            let mut last = None;
            let mut last_id = ROOT;
            for item in &pending {
                if last != Some(item.node) {
                    last = Some(item.node);
                    last_id =
                        match self.probe(item.node, &additions, &mut PrefixProbeStats::default()) {
                            Probe::Hit(id) => id,
                            Probe::Vacant(slot) => {
                                if additions.len() == additions_bound {
                                    return Err(capacity_error(
                                        "history",
                                        self.nodes.len() + additions.len() + 1,
                                        self.max_nodes,
                                    ));
                                }
                                let id = self.nodes.len() + additions.len() + 1;
                                additions.push(Addition {
                                    slot,
                                    node: item.node,
                                });
                                id as HistoryId
                            }
                            Probe::Exhausted => {
                                return Err(capacity_error(
                                    "history lookup",
                                    self.nodes.len() + additions.len(),
                                    self.slots.len(),
                                ));
                            }
                        };
                }
                ids[item.alias] = last_id;
            }
        }
        Ok(PrefixPlan {
            instance: self.instance,
            base_count: self.nodes.len(),
            ids,
            additions,
            allocation_bytes: allocated,
        })
    }

    pub fn validate_plan(&self, plan: &PrefixPlan) -> Result<(), StoreError> {
        // Each committed prefix and slot is immutable; only append publication
        // changes the dictionary, and increases the node count monotonically.
        if self.instance != plan.instance || self.nodes.len() != plan.base_count {
            return Err(StoreError::Stale);
        }
        Ok(())
    }

    pub fn commit(&mut self, plan: PrefixPlan) -> Result<(), StoreError> {
        self.validate_plan(&plan)?;
        self.publish(plan);
        Ok(())
    }

    /// Only call after validating the exact base dictionary. All storage was
    /// reserved at construction, and each placement was simulated beforehand.
    pub(crate) fn publish(&mut self, plan: PrefixPlan) {
        for addition in plan.additions {
            self.nodes.push(addition.node);
            self.slots[addition.slot] = self.nodes.len() as HistoryId;
        }
    }
}
