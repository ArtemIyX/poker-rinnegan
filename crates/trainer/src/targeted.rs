//! Targeted opponent sampling on the exact R1 random grid.
use crate::{PathEdge, TrainError};
use rinnegan_abstraction::{MAX_MENU_WIDTH, MenuId};
use rinnegan_game::{HandContext, Phase, PublicState, ValidatedRules, apply, reveal_next};
use serde::{Deserialize, Serialize};

pub const GRID: u64 = 1 << 53;
pub const MAX_BRANCHES: usize = 32;
pub const DEPTH_CAP: u8 = 8;
pub const MAX_WEIGHT: f64 = 5.960_464_477_539_062_5;
/// Eight rounded divisions/products, with a conservative sixteen-epsilon bound.
const WEIGHT_LIMIT: f64 = MAX_WEIGHT * (1.0 + 16.0 * f64::EPSILON);
const HISTOGRAM_BINS: usize = 32;
const MAX_TRACE: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Node {
    children: [Option<u16>; MAX_MENU_WIDTH + 3],
    branches: u32,
    ends: u32,
}
impl Default for Node {
    fn default() -> Self {
        Self {
            children: [None; MAX_MENU_WIDTH + 3],
            branches: 0,
            ends: 0,
        }
    }
}

fn edge_index(edge: PathEdge) -> Result<usize, TrainError> {
    let (tag, value) = edge.encoded();
    match (tag, value as usize) {
        (0, n) if n < MAX_MENU_WIDTH => Ok(n),
        (1, n @ 1..=3) => Ok(MAX_MENU_WIDTH + n - 1),
        _ => Err(TrainError::Invalid("invalid targeted path edge")),
    }
}

/// Immutable prefix dictionary. Branch IDs retain the frozen input order.
/// Public rule replay and parent admission belong to the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetTrie {
    paths: Vec<Vec<PathEdge>>,
    nodes: Vec<Node>,
}
impl TargetTrie {
    pub fn new(paths: Vec<Vec<PathEdge>>) -> Result<Self, TrainError> {
        if paths.is_empty()
            || paths.len() > MAX_BRANCHES
            || paths.iter().any(|p| p.is_empty() || p.len() > 244)
        {
            return Err(TrainError::Invalid("invalid targeted path count"));
        }
        let mut nodes = Vec::new();
        nodes
            .try_reserve_exact(1 + paths.iter().map(Vec::len).sum::<usize>())
            .map_err(|_| TrainError::Limit("targeted trie allocation"))?;
        nodes.push(Node::default());
        for (branch, path) in paths.iter().enumerate() {
            if path.is_empty()
                || path.len() > 244
                || paths[..branch].contains(path)
                || !matches!(path.last(), Some(PathEdge::ActionOrdinal(_)))
            {
                return Err(TrainError::Invalid("invalid or duplicate targeted path"));
            }
            let bit = 1 << branch;
            let mut index = 0;
            nodes[index].branches |= bit;
            for &edge in path {
                let slot = edge_index(edge)?;
                index = match nodes[index].children[slot] {
                    Some(child) => usize::from(child),
                    None => {
                        let child = u16::try_from(nodes.len())
                            .map_err(|_| TrainError::Limit("targeted trie nodes"))?;
                        nodes[index].children[slot] = Some(child);
                        nodes.push(Node::default());
                        usize::from(child)
                    }
                };
                nodes[index].branches |= bit;
            }
            nodes[index].ends |= bit;
        }
        Ok(Self { paths, nodes })
    }

    /// Validate every selected action against the posted-blind public rules.
    /// Independent of private cards; a fixed deal supplies chance transitions.
    pub fn validate_rules(&self, rules: &ValidatedRules) -> Result<(), TrainError> {
        let context = HandContext::new("targeted-path-replay", rinnegan_cards::deal(17, 0))?;
        for path in &self.paths {
            let mut state = PublicState::with_context(rules, &context)?;
            for edge in path {
                state = match (*edge, &state.snapshot().phase) {
                    (PathEdge::ActionOrdinal(index), Phase::Betting { actor }) => {
                        let menu = MenuId::SmallV1.generate(&state, *actor)?;
                        let action = *menu
                            .actions()
                            .get(usize::from(index))
                            .ok_or(TrainError::Invalid("targeted replay ordinal"))?;
                        apply(&state, *actor, action)?
                    }
                    (PathEdge::Street(street), Phase::Chance { next_street })
                        if street == *next_street =>
                    {
                        reveal_next(&state, &context)?
                    }
                    _ => return Err(TrainError::Invalid("targeted path is not replayable")),
                };
            }
        }
        Ok(())
    }

    /// Canonical prefix node indices, including root and selected child.
    pub fn branch_prefix_nodes(&self, branch: usize) -> Option<Vec<usize>> {
        let path = self.paths.get(branch)?;
        let mut node = 0;
        let mut nodes = vec![node];
        for &edge in path {
            node = usize::from(self.nodes[node].children[edge_index(edge).ok()?]?);
            nodes.push(node);
        }
        Some(nodes)
    }

    pub fn paths(&self) -> &[Vec<PathEdge>] {
        &self.paths
    }
    pub fn digest(&self) -> Result<String, TrainError> {
        Ok(blake3::hash(&serde_json::to_vec(&self.paths)?)
            .to_hex()
            .to_string())
    }
    pub fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.nodes.capacity() * size_of::<Node>()
            + self.paths.capacity() * size_of::<Vec<PathEdge>>()
            + self
                .paths
                .iter()
                .map(|p| p.capacity() * size_of::<PathEdge>())
                .sum::<usize>()
    }
    fn mask(&self, node: Option<u16>) -> u8 {
        node.map_or(0, |node| {
            self.nodes[usize::from(node)].children[..MAX_MENU_WIDTH]
                .iter()
                .enumerate()
                .fold(0, |mask, (i, c)| mask | (u8::from(c.is_some()) << i))
        })
    }

    pub fn completed_branches(&self, path: &[PathEdge]) -> u32 {
        let mut state = PathState::root(true);
        for &edge in path {
            state = state.advance(Some(self), edge);
        }
        state.completed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Targeting {
    pub trie: TargetTrie,
    pub treatment: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PathState {
    pub node: Option<u16>,
    pub completed: u32,
    pub corrections: u8,
    pub weight: f64,
}
impl PathState {
    pub(crate) fn root(enabled: bool) -> Self {
        Self {
            node: enabled.then_some(0),
            completed: 0,
            corrections: 0,
            weight: 1.0,
        }
    }
    pub(crate) fn advance(mut self, trie: Option<&TargetTrie>, edge: PathEdge) -> Self {
        self.node = self.node.and_then(|node| {
            trie.and_then(|trie| {
                edge_index(edge)
                    .ok()
                    .and_then(|i| trie.nodes[usize::from(node)].children[i])
            })
        });
        if let (Some(trie), Some(node)) = (trie, self.node) {
            self.completed |= trie.nodes[usize::from(node)].ends;
        }
        self
    }
    pub(crate) fn corrected(mut self, ratio: f64) -> Result<Self, TrainError> {
        self.corrections = self
            .corrections
            .checked_add(1)
            .ok_or(TrainError::Numeric("targeted correction depth"))?;
        self.weight *= ratio;
        if self.corrections > DEPTH_CAP
            || !self.weight.is_finite()
            || self.weight <= 0.0
            || self.weight > WEIGHT_LIMIT
        {
            return Err(TrainError::Numeric("targeted cumulative weight"));
        }
        Ok(self)
    }
}

/// Exact effective ticket counts for the ordered CDF, skipping zeros. For all
/// but the final positive entry the last exclusive ticket is ceil(CDF * 2^53).
/// The final positive entry receives every remaining ticket (R1 fallback).
pub fn baseline_tickets(policy: &[f64]) -> Result<[u64; MAX_MENU_WIDTH], TrainError> {
    if !(2..=MAX_MENU_WIDTH).contains(&policy.len()) {
        return Err(TrainError::Invalid("targeted policy width"));
    }
    rinnegan_cfr::sample::choose_weighted(policy, 0.0)?;
    let last = policy
        .iter()
        .rposition(|&p| p > 0.0)
        .ok_or(TrainError::Numeric("targeted empty policy"))?;
    let mut tickets = [0; MAX_MENU_WIDTH];
    let mut cumulative = 0.0;
    let mut prior = 0;
    for (i, &p) in policy.iter().enumerate() {
        if p > 0.0 {
            cumulative += p;
            let end = if i == last {
                GRID
            } else {
                (cumulative * GRID as f64).ceil().min(GRID as f64) as u64
            };
            tickets[i] = end
                .checked_sub(prior)
                .ok_or(TrainError::Numeric("targeted CDF boundary"))?;
            prior = end;
        }
    }
    Ok(tickets)
}

#[derive(Clone, Debug)]
pub struct Proposal {
    pub baseline: [u64; MAX_MENU_WIDTH],
    pub tickets: [u64; MAX_MENU_WIDTH],
}
impl Proposal {
    pub fn probability(&self, i: usize) -> f64 {
        self.tickets[i] as f64 / GRID as f64
    }
    pub fn ratio(&self, i: usize) -> Result<f64, TrainError> {
        let c = self.baseline.get(i).copied().unwrap_or(0);
        let q = self.tickets.get(i).copied().unwrap_or(0);
        if c == 0 || q == 0 || u128::from(c) * 4 > u128::from(q) * 5 {
            return Err(TrainError::Numeric("targeted proposal support or weight"));
        }
        let ratio = c as f64 / q as f64;
        if !ratio.is_finite() || ratio > 1.25 || ratio <= 0.0 {
            return Err(TrainError::Numeric("targeted factor"));
        }
        Ok(ratio)
    }
}

pub fn proposal(policy: &[f64], selected: u8) -> Result<Option<Proposal>, TrainError> {
    let baseline = baseline_tickets(policy)?;
    let eligible = |i: usize| selected & (1 << i) != 0 && baseline[i] > 0;
    let mass: u64 = (0..policy.len())
        .filter(|&i| eligible(i))
        .map(|i| baseline[i])
        .sum();
    if mass == 0 {
        return Ok(None);
    }
    let mut tickets = baseline.map(|n| (4 * n).div_ceil(5));
    let residual = GRID - tickets.iter().sum::<u64>();
    let mut remainders = [(0u128, 0usize); MAX_MENU_WIDTH];
    let mut remaining = residual;
    let mut eligible_count = 0;
    for i in 0..policy.len() {
        if eligible(i) {
            let numerator = u128::from(residual) * u128::from(baseline[i]);
            let allocation = (numerator / u128::from(mass)) as u64;
            tickets[i] += allocation;
            remaining -= allocation;
            remainders[eligible_count] = (numerator % u128::from(mass), i);
            eligible_count += 1;
        }
    }
    remainders[..eligible_count].sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    if remaining as usize >= eligible_count && remaining != 0 {
        return Err(TrainError::Numeric("targeted largest remainder"));
    }
    for &(_, i) in &remainders[..remaining as usize] {
        tickets[i] += 1;
    }
    let proposal = Proposal { baseline, tickets };
    let mut deviation = 0.0;
    for i in 0..policy.len() {
        let p = baseline[i] as f64 / GRID as f64;
        let expected = 0.8 * p
            + if eligible(i) {
                0.2 * baseline[i] as f64 / mass as f64
            } else {
                0.0
            };
        deviation += (proposal.probability(i) - expected).abs();
        if baseline[i] > 0 {
            proposal.ratio(i)?;
        } else if tickets[i] != 0 {
            return Err(TrainError::Numeric("targeted invented support"));
        }
    }
    if tickets.iter().sum::<u64>() != GRID || deviation > 1e-12 {
        return Err(TrainError::Numeric("targeted mixture deviation"));
    }
    Ok(Some(proposal))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefixCounts {
    pub reach: u64,
    pub opponent_opportunities: u64,
    pub zero_support: u64,
    /// Per-edge opportunity attributed at the desired child, even if never reached.
    pub desired_opportunities: u64,
    pub desired_zero_support: u64,
    pub target_enumerations: u64,
    pub forced: u64,
    pub sampled_entries: u64,
    pub child_entries: u64,
}
impl PrefixCounts {
    fn merge(&mut self, other: Self) -> Result<(), TrainError> {
        add(&mut self.reach, other.reach)?;
        add(
            &mut self.opponent_opportunities,
            other.opponent_opportunities,
        )?;
        add(&mut self.zero_support, other.zero_support)?;
        add(&mut self.desired_opportunities, other.desired_opportunities)?;
        add(&mut self.desired_zero_support, other.desired_zero_support)?;
        add(&mut self.target_enumerations, other.target_enumerations)?;
        add(&mut self.forced, other.forced)?;
        add(&mut self.sampled_entries, other.sampled_entries)?;
        add(&mut self.child_entries, other.child_entries)
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeCounts {
    pub target_decisions: u64,
    pub emitted_deltas: u64,
    pub nonzero_contributions: u64,
}
impl OutcomeCounts {
    fn merge(&mut self, other: Self) -> Result<(), TrainError> {
        add(&mut self.target_decisions, other.target_decisions)?;
        add(&mut self.emitted_deltas, other.emitted_deltas)?;
        add(&mut self.nonzero_contributions, other.nonzero_contributions)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WeightCounts {
    pub count: u64,
    pub sum: f64,
    pub sum_squared: f64,
    pub maximum: f64,
    /// Equal-width histogram over [0, MAX_WEIGHT]. Exact count, bounded
    /// quantile intervals; last bin includes the documented rounding margin.
    pub histogram: [u64; HISTOGRAM_BINS],
}
impl WeightCounts {
    pub fn variance(&self) -> Option<f64> {
        (self.count != 0).then(|| {
            (self.sum_squared / self.count as f64 - (self.sum / self.count as f64).powi(2)).max(0.0)
        })
    }
    pub fn effective_sample_size(&self) -> Option<f64> {
        (self.sum_squared > 0.0).then(|| self.sum.powi(2) / self.sum_squared)
    }
    pub fn quantile_interval(&self, p: f64) -> Option<[f64; 2]> {
        if self.count == 0 || !(0.0..=1.0).contains(&p) {
            return None;
        }
        let rank = ((self.count - 1) as f64 * p).floor() as u64;
        let mut cumulative = 0u64;
        for (i, &n) in self.histogram.iter().enumerate() {
            cumulative = cumulative.checked_add(n)?;
            if cumulative > rank {
                let width = MAX_WEIGHT / HISTOGRAM_BINS as f64;
                return Some([
                    width * i as f64,
                    if i + 1 == HISTOGRAM_BINS {
                        WEIGHT_LIMIT
                    } else {
                        width * (i + 1) as f64
                    },
                ]);
            }
        }
        None
    }
    fn record(&mut self, weight: f64) -> Result<(), TrainError> {
        add(&mut self.count, 1)?;
        self.sum += weight;
        self.sum_squared += weight * weight;
        self.maximum = self.maximum.max(weight);
        let bin = ((weight / MAX_WEIGHT * HISTOGRAM_BINS as f64) as usize).min(HISTOGRAM_BINS - 1);
        add(&mut self.histogram[bin], 1)
    }
    fn merge(&mut self, other: &Self) -> Result<(), TrainError> {
        add(&mut self.count, other.count)?;
        self.sum += other.sum;
        self.sum_squared += other.sum_squared;
        self.maximum = self.maximum.max(other.maximum);
        for (dst, src) in self.histogram.iter_mut().zip(other.histogram) {
            add(dst, src)?;
        }
        if !self.sum.is_finite() || !self.sum_squared.is_finite() {
            return Err(TrainError::Numeric("targeted weight moment"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceExample {
    pub pass: u64,
    pub node: u16,
    pub unit53: u64,
    pub action: usize,
    pub depth: u8,
    pub weight: f64,
    pub baseline: [u64; MAX_MENU_WIDTH],
    pub proposal: [u64; MAX_MENU_WIDTH],
    pub factor: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Telemetry {
    /// Trie node, then target seat. Prefixes shared by selected branches use
    /// one physical count; branch-level projections retain overlap.
    pub prefix: Vec<[PrefixCounts; 6]>,
    /// Branch, target seat, street; after entering the branch's exact child.
    pub branches: Vec<[[OutcomeCounts; 4]; 6]>,
    pub pooled: [[OutcomeCounts; 4]; 6],
    pub weights: [[WeightCounts; 4]; 6],
    pub traces: Vec<TraceExample>,
}
fn add(target: &mut u64, n: u64) -> Result<(), TrainError> {
    *target = target
        .checked_add(n)
        .ok_or(TrainError::Numeric("targeted counter overflow"))?;
    Ok(())
}
impl Telemetry {
    pub fn reserved_bytes(trie: &TargetTrie) -> usize {
        size_of::<Self>()
            + trie.nodes.len() * size_of::<[PrefixCounts; 6]>()
            + trie.paths.len() * size_of::<[[OutcomeCounts; 4]; 6]>()
            + MAX_TRACE * size_of::<TraceExample>()
    }

    pub fn new(trie: &TargetTrie) -> Result<Self, TrainError> {
        let mut prefix = Vec::new();
        prefix
            .try_reserve_exact(trie.nodes.len())
            .map_err(|_| TrainError::Limit("targeted prefix counters"))?;
        prefix.resize(trie.nodes.len(), Default::default());
        let mut branches = Vec::new();
        branches
            .try_reserve_exact(trie.paths.len())
            .map_err(|_| TrainError::Limit("targeted branch counters"))?;
        branches.resize(trie.paths.len(), Default::default());
        let mut traces = Vec::new();
        traces
            .try_reserve_exact(MAX_TRACE)
            .map_err(|_| TrainError::Limit("targeted traces"))?;
        Ok(Self {
            prefix,
            branches,
            pooled: Default::default(),
            weights: Default::default(),
            traces,
        })
    }
    pub fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.prefix.capacity() * size_of::<[PrefixCounts; 6]>()
            + self.branches.capacity() * size_of::<[[OutcomeCounts; 4]; 6]>()
            + self.traces.capacity() * size_of::<TraceExample>()
    }
    pub fn validate(&self, targeting: &Targeting) -> Result<(), TrainError> {
        if self.prefix.len() != targeting.trie.nodes.len()
            || self.branches.len() != targeting.trie.paths.len()
            || self.traces.len() > MAX_TRACE
            || self.traces.iter().any(|e| {
                usize::from(e.node) >= self.prefix.len()
                    || e.depth > DEPTH_CAP
                    || e.unit53 >= GRID
                    || e.action >= MAX_MENU_WIDTH
                    || !e.weight.is_finite()
                    || e.weight <= 0.0
                    || e.weight > WEIGHT_LIMIT
                    || !(0.0 < e.factor && e.factor <= 1.25)
                    || e.baseline.iter().map(|&n| u128::from(n)).sum::<u128>() != u128::from(GRID)
                    || e.proposal.iter().map(|&n| u128::from(n)).sum::<u128>() != u128::from(GRID)
                    || e.baseline.get(e.action).copied().unwrap_or(0) == 0
                    || e.proposal.get(e.action).copied().unwrap_or(0) == 0
                    || (!targeting.treatment
                        && (e.depth != 0
                            || e.weight != 1.0
                            || e.factor != 1.0
                            || e.baseline != e.proposal))
            })
            || self.prefix.iter().enumerate().any(|(i, counts)| {
                counts.iter().any(|c| {
                    c.sampled_entries > c.child_entries
                        || (i == 0 && (c.child_entries != 0 || c.desired_opportunities != 0))
                        || c.desired_zero_support > c.desired_opportunities
                        || (i != 0 && c.reach != c.child_entries)
                        || c.opponent_opportunities > c.reach
                        || c.forced > c.reach
                        || u128::from(c.target_enumerations)
                            > u128::from(c.reach) * MAX_MENU_WIDTH as u128
                        || u128::from(c.zero_support)
                            > u128::from(c.opponent_opportunities) * MAX_MENU_WIDTH as u128
                })
            })
            || self
                .branches
                .iter()
                .flatten()
                .flatten()
                .chain(self.pooled.iter().flatten())
                .any(|c| {
                    c.nonzero_contributions > c.emitted_deltas
                        || u128::from(c.emitted_deltas)
                            > u128::from(c.target_decisions) * MAX_MENU_WIDTH as u128
                })
            || self.weights.iter().flatten().any(|w| {
                !w.sum.is_finite()
                    || !w.sum_squared.is_finite()
                    || !w.maximum.is_finite()
                    || w.maximum > WEIGHT_LIMIT
                    || w.sum < 0.0
                    || w.sum_squared < 0.0
                    || w.histogram
                        .iter()
                        .try_fold(0u64, |sum, &n| sum.checked_add(n))
                        != Some(w.count)
            })
        {
            return Err(TrainError::Invalid("invalid targeted telemetry"));
        }
        for (index, node) in targeting.trie.nodes.iter().enumerate() {
            for seat in 0..6 {
                let parent = self.prefix[index][seat];
                let mut zero = 0u64;
                for child in node.children[..MAX_MENU_WIDTH].iter().flatten() {
                    let child = self.prefix[usize::from(*child)][seat];
                    if child.desired_opportunities != parent.opponent_opportunities {
                        return Err(TrainError::Invalid("targeted desired edge opportunity"));
                    }
                    add(&mut zero, child.desired_zero_support)?;
                }
                if zero != parent.zero_support {
                    return Err(TrainError::Invalid("targeted desired edge support"));
                }
            }
        }
        Ok(())
    }
    pub fn merge(&mut self, other: &Self) -> Result<(), TrainError> {
        if self.prefix.len() != other.prefix.len() || self.branches.len() != other.branches.len() {
            return Err(TrainError::Invalid("targeted telemetry shape"));
        }
        for (dst, src) in self
            .prefix
            .iter_mut()
            .flatten()
            .zip(other.prefix.iter().flatten())
        {
            dst.merge(*src)?;
        }
        for (dst, src) in self
            .branches
            .iter_mut()
            .flatten()
            .flatten()
            .zip(other.branches.iter().flatten().flatten())
        {
            dst.merge(*src)?;
        }
        for (dst, src) in self
            .pooled
            .iter_mut()
            .flatten()
            .zip(other.pooled.iter().flatten())
        {
            dst.merge(*src)?;
        }
        for (dst, src) in self
            .weights
            .iter_mut()
            .flatten()
            .zip(other.weights.iter().flatten())
        {
            dst.merge(src)?;
        }
        let retain = MAX_TRACE
            .checked_sub(self.traces.len())
            .ok_or(TrainError::Invalid("targeted trace shape"))?
            .min(other.traces.len());
        self.traces
            .try_reserve_exact(retain)
            .map_err(|_| TrainError::Limit("targeted trace merge"))?;
        self.traces.extend_from_slice(&other.traces[..retain]);
        Ok(())
    }
    pub(crate) fn reach(&mut self, path: PathState, seat: usize) -> Result<(), TrainError> {
        if let Some(node) = path.node {
            add(&mut self.prefix[usize::from(node)][seat].reach, 1)?;
        }
        Ok(())
    }
    pub(crate) fn edge(
        &mut self,
        next: PathState,
        seat: usize,
        sampled: bool,
    ) -> Result<(), TrainError> {
        if let Some(node) = next.node {
            let counts = &mut self.prefix[usize::from(node)][seat];
            add(&mut counts.reach, 1)?;
            add(&mut counts.child_entries, 1)?;
            if sampled {
                add(&mut counts.sampled_entries, 1)?;
            }
        }
        Ok(())
    }
    pub(crate) fn forced(&mut self, path: PathState, seat: usize) -> Result<(), TrainError> {
        if let Some(node) = path.node {
            add(&mut self.prefix[usize::from(node)][seat].forced, 1)?;
        }
        Ok(())
    }
    pub(crate) fn opponent(
        &mut self,
        trie: &TargetTrie,
        path: PathState,
        seat: usize,
        baseline: &[u64; MAX_MENU_WIDTH],
    ) -> Result<(), TrainError> {
        let node = usize::from(path.node.ok_or(TrainError::Invalid(
            "targeted opportunity without trie node",
        ))?);
        add(&mut self.prefix[node][seat].opponent_opportunities, 1)?;
        let mut zero = 0;
        // A shared desired edge is one opportunity, regardless of how many
        // selected branches continue through it. Each distinct legal edge
        // keeps its own support result on the exact child prefix.
        for (i, &child) in trie.nodes[node].children[..MAX_MENU_WIDTH]
            .iter()
            .enumerate()
        {
            if let Some(child) = child {
                let counts = &mut self.prefix[usize::from(child)][seat];
                add(&mut counts.desired_opportunities, 1)?;
                if baseline[i] == 0 {
                    add(&mut counts.desired_zero_support, 1)?;
                    zero += 1;
                }
            }
        }
        add(&mut self.prefix[node][seat].zero_support, zero)
    }
    pub(crate) fn target(
        &mut self,
        path: PathState,
        seat: usize,
        street: usize,
        deltas: &[f64],
    ) -> Result<(), TrainError> {
        if let Some(node) = path.node {
            add(
                &mut self.prefix[usize::from(node)][seat].target_enumerations,
                deltas.len() as u64,
            )?;
        }
        self.weights[seat][street].record(path.weight)?;
        if path.completed != 0 {
            let contribution = OutcomeCounts {
                target_decisions: 1,
                emitted_deltas: deltas.len() as u64,
                nonzero_contributions: deltas.iter().filter(|&&d| d != 0.0).count() as u64,
            };
            self.pooled[seat][street].merge(contribution)?;
            for (i, branch) in self.branches.iter_mut().enumerate() {
                if path.completed & (1 << i) != 0 {
                    branch[seat][street].merge(contribution)?;
                }
            }
        }
        Ok(())
    }
    pub(crate) fn example(&mut self, example: TraceExample) {
        if self.traces.len() < MAX_TRACE {
            self.traces.push(example);
        }
    }
}

impl Targeting {
    pub(crate) fn choices(&self, state: PathState) -> u8 {
        self.trie.mask(state.node)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_desired_edges_keep_independent_support() {
        let trie = TargetTrie::new(vec![
            vec![PathEdge::ActionOrdinal(1)],
            vec![PathEdge::ActionOrdinal(1), PathEdge::ActionOrdinal(0)],
            vec![PathEdge::ActionOrdinal(2)],
        ])
        .unwrap();
        let root = PathState::root(true);
        let mut telemetry = Telemetry::new(&trie).unwrap();
        telemetry.reach(root, 0).unwrap();
        let baseline = baseline_tickets(&[0.5, 0.5, 0.0]).unwrap();
        telemetry.opponent(&trie, root, 0, &baseline).unwrap();
        let one = trie.branch_prefix_nodes(0).unwrap()[1];
        assert_eq!(one, trie.branch_prefix_nodes(1).unwrap()[1]);
        let two = trie.branch_prefix_nodes(2).unwrap()[1];
        assert_eq!(telemetry.prefix[0][0].opponent_opportunities, 1);
        assert_eq!(telemetry.prefix[0][0].zero_support, 1);
        assert_eq!(telemetry.prefix[one][0].desired_opportunities, 1);
        assert_eq!(telemetry.prefix[one][0].desired_zero_support, 0);
        assert_eq!(telemetry.prefix[two][0].desired_opportunities, 1);
        assert_eq!(telemetry.prefix[two][0].desired_zero_support, 1);
        telemetry
            .validate(&Targeting {
                trie,
                treatment: false,
            })
            .unwrap();
    }

    #[test]
    fn path_state_depth_and_siblings() {
        let trie = TargetTrie::new(vec![
            vec![PathEdge::ActionOrdinal(1)],
            vec![PathEdge::ActionOrdinal(1), PathEdge::ActionOrdinal(0)],
        ])
        .unwrap();
        let root = PathState::root(true);
        let mut branch = root.advance(Some(&trie), PathEdge::ActionOrdinal(1));
        assert_eq!(branch.completed, 1);
        for _ in 0..DEPTH_CAP {
            branch = branch.corrected(1.25).unwrap();
        }
        assert_eq!(branch.weight, MAX_WEIGHT);
        assert!(branch.corrected(1.0).is_err());
        let next = branch.advance(Some(&trie), PathEdge::ActionOrdinal(0));
        assert_eq!(next.completed, 3);
        assert_eq!(next.corrections, DEPTH_CAP);
        let sibling = root.advance(Some(&trie), PathEdge::ActionOrdinal(0));
        assert_eq!(sibling.completed, 0);
        assert!(sibling.node.is_none());
        assert_eq!(sibling.weight.to_bits(), 1.0f64.to_bits());
        assert_eq!(sibling.corrections, 0);
        assert!(root.corrected(f64::INFINITY).is_err());
    }
}
