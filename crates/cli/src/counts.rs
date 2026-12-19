//! Exact public betting-history counts and resource-bounded suffix traversal.
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    mem::size_of,
    time::{Duration, Instant},
};

use rinnegan_abstraction::{MAX_MENU_WIDTH, MenuId};
use rinnegan_game::{
    Action, ActionError, HandContext, Phase, PublicEvent, PublicState, SEAT_COUNT, Seat, Snapshot,
    Street, apply, reveal_next, settle,
};
use serde::{Serialize, Serializer};
use thiserror::Error;

const STREETS: usize = 4;
// At most three ordinary increases and six all-in price increases per street.
const INCREASES: usize = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count(pub u128);

impl Serialize for Count {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl Count {
    pub fn checked_add(self, other: Self) -> Result<Self, CountError> {
        Ok(Self(
            self.0.checked_add(other.0).ok_or(CountError::Overflow)?,
        ))
    }

    pub fn checked_mul(self, other: Self) -> Result<Self, CountError> {
        Ok(Self(
            self.0.checked_mul(other.0).ok_or(CountError::Overflow)?,
        ))
    }

    fn add(&mut self, other: Self) -> Result<(), CountError> {
        *self = self.checked_add(other)?;
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum CountError {
    #[error("u128 sizing count overflow")]
    Overflow,
    #[error(transparent)]
    Game(#[from] ActionError),
    #[error(transparent)]
    Menu(#[from] rinnegan_abstraction::MenuError),
    #[error("sizing invariant: {0}")]
    Invariant(&'static str),
    #[error("unable to allocate bounded sizing memo")]
    Allocation,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Decisions {
    pub decisions: Count,
    pub forced_actions: Count,
    pub action_slots: Count,
}

impl Decisions {
    fn observe(&mut self, width: usize) -> Result<(), CountError> {
        if width == 1 {
            self.forced_actions.add(Count(1))?;
        } else {
            self.decisions.add(Count(1))?;
            self.action_slots.add(Count(width as u128))?;
        }
        Ok(())
    }

    fn add(&mut self, other: &Self) -> Result<(), CountError> {
        self.decisions.add(other.decisions)?;
        self.forced_actions.add(other.forced_actions)?;
        self.action_slots.add(other.action_slots)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StreetCounts {
    pub histories: Count,
    pub betting: Decisions,
    pub reveals: Count,
    pub showdowns: Count,
    pub forced_transitions: Count,
    pub terminals: Count,
    pub width: [Count; MAX_MENU_WIDTH + 1],
    pub by_actor: [Decisions; SEAT_COUNT],
    pub by_active_players: [Decisions; SEAT_COUNT + 1],
    pub by_price_increases: [Decisions; INCREASES],
}

impl StreetCounts {
    fn add(&mut self, other: &Self) -> Result<(), CountError> {
        self.histories.add(other.histories)?;
        self.betting.add(&other.betting)?;
        self.reveals.add(other.reveals)?;
        self.showdowns.add(other.showdowns)?;
        self.forced_transitions.add(other.forced_transitions)?;
        self.terminals.add(other.terminals)?;
        for (left, right) in self.width.iter_mut().zip(other.width) {
            left.add(right)?;
        }
        for (left, right) in self.by_actor.iter_mut().zip(&other.by_actor) {
            left.add(right)?;
        }
        for (left, right) in self
            .by_active_players
            .iter_mut()
            .zip(&other.by_active_players)
        {
            left.add(right)?;
        }
        for (left, right) in self
            .by_price_increases
            .iter_mut()
            .zip(&other.by_price_increases)
        {
            left.add(right)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TreeCounts {
    /// Preflop, flop, turn, river in that order.
    pub streets: [StreetCounts; STREETS],
    pub max_depth: Count,
}

impl TreeCounts {
    /// Add one outgoing path's suffix, counting every history on that path.
    pub fn append_child(&mut self, child: &Self) -> Result<(), CountError> {
        for (left, right) in self.streets.iter_mut().zip(&child.streets) {
            left.add(right)?;
        }
        let depth = child.max_depth.checked_add(Count(1))?;
        self.max_depth.0 = self.max_depth.0.max(depth.0);
        Ok(())
    }
}

fn street_index(street: Street) -> usize {
    match street {
        Street::Preflop => 0,
        Street::Flop => 1,
        Street::Turn => 2,
        Street::River => 3,
    }
}

fn price_increases(snapshot: &Snapshot) -> usize {
    snapshot.history.iter().rev()
        .take_while(|event| matches!(event, PublicEvent::Action(action) if action.street == snapshot.street))
        .filter(|event| matches!(event, PublicEvent::Action(action) if matches!(action.action, Action::RaiseTo(_))))
        .count()
}

/// Full future betting state. History order remains outside this key, and the
/// representative deal and initial rule parameters are fixed for the traversal.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SuffixKey {
    rules: [u8; 32],
    menu: [u8; 32],
    street: usize,
    phase: usize,
    active: [bool; SEAT_COUNT],
    commitments: [u64; SEAT_COUNT],
    net_commitments: [u64; SEAT_COUNT],
    paid: [u64; SEAT_COUNT],
    stacks: [u64; SEAT_COUNT],
    pot: u64,
    price: u64,
    increment: u64,
    pending: [bool; SEAT_COUNT],
    faced: [Option<u64>; SEAT_COUNT],
    increases: usize,
}

impl SuffixKey {
    fn new(snapshot: &Snapshot, menu: MenuId) -> Self {
        let phase = match snapshot.phase {
            Phase::Betting { actor } => actor.index(),
            Phase::Chance { next_street } => SEAT_COUNT + street_index(next_street),
            Phase::Showdown => SEAT_COUNT + STREETS,
            Phase::Terminal { .. } => SEAT_COUNT + STREETS + 1,
        };
        Self {
            rules: *snapshot.rules.as_bytes(),
            menu: *menu.digest().as_bytes(),
            street: street_index(snapshot.street),
            phase,
            active: snapshot.active,
            commitments: snapshot.commitments.map(|chips| chips.get()),
            net_commitments: snapshot.net_commitments.map(|chips| chips.get()),
            paid: snapshot.street_paid.map(|chips| chips.get()),
            stacks: snapshot.stacks.map(|chips| chips.get()),
            pot: snapshot.pot.get(),
            price: snapshot.price.get(),
            increment: snapshot.last_full_increment.get(),
            pending: snapshot.pending,
            faced: snapshot
                .last_acted_price
                .map(|price| price.map(|chips| chips.get())),
            increases: price_increases(snapshot),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SizeLimits {
    pub max_nodes: u64,
    pub max_seconds: u64,
    pub max_memo_bytes: usize,
}

impl Default for SizeLimits {
    fn default() -> Self {
        Self {
            max_nodes: 100_000,
            max_seconds: 30,
            max_memo_bytes: 16 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    NodeBudget,
    TimeBudget,
    MemoBudget,
}

#[derive(Debug, Serialize)]
pub struct CountReport {
    pub status: &'static str,
    pub reason: Option<StopReason>,
    pub limits: SizeLimits,
    pub elapsed_ms: u64,
    pub visited: Count,
    pub expanded: Count,
    pub memo_hits: Count,
    pub memo_entries: Count,
    pub memo_bytes: usize,
    pub frontier: Count,
    pub counts: TreeCounts,
}

struct MemoEntry {
    key: SuffixKey,
    counts: TreeCounts,
}

/// Fixed-capacity open addressing keeps the allocated element storage within
/// the explicit memo budget regardless of hash distribution or input shape.
struct Memo {
    slots: Vec<Option<MemoEntry>>,
    len: usize,
    max_entries: usize,
}

impl Memo {
    fn new(budget: usize) -> Result<Self, CountError> {
        let slots = budget.saturating_sub(size_of::<Self>()) / size_of::<Option<MemoEntry>>();
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(slots)
            .map_err(|_| CountError::Allocation)?;
        if storage.capacity() > slots {
            return Err(CountError::Allocation);
        }
        storage.resize_with(slots, || None);
        Ok(Self {
            slots: storage,
            len: 0,
            max_entries: slots - slots.div_ceil(4),
        })
    }

    fn bytes(&self) -> usize {
        if self.slots.is_empty() {
            0
        } else {
            size_of::<Self>() + self.slots.capacity() * size_of::<Option<MemoEntry>>()
        }
    }

    fn index(&self, key: &SuffixKey) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mut hash = DefaultHasher::new();
        key.hash(&mut hash);
        let mut index = (hash.finish() % self.slots.len() as u64) as usize;
        for _ in 0..self.slots.len() {
            match &self.slots[index] {
                Some(entry) if &entry.key != key => {
                    index += 1;
                    if index == self.slots.len() {
                        index = 0;
                    }
                }
                _ => return Some(index),
            }
        }
        None
    }

    fn get(&self, key: &SuffixKey) -> Option<&TreeCounts> {
        self.slots[self.index(key)?]
            .as_ref()
            .map(|entry| &entry.counts)
    }

    fn insert(&mut self, key: SuffixKey, counts: TreeCounts) -> bool {
        if self.len == self.max_entries {
            return false;
        }
        let Some(index) = self.index(&key) else {
            return false;
        };
        if self.slots[index].is_none() {
            self.len += 1;
            self.slots[index] = Some(MemoEntry { key, counts });
        }
        true
    }
}

enum Edges {
    Actions {
        actor: Seat,
        actions: [Action; MAX_MENU_WIDTH],
        len: usize,
        cursor: usize,
    },
    Reveal,
    Settle,
    Done,
}

impl Edges {
    fn remaining(&self) -> usize {
        match self {
            Self::Actions { len, cursor, .. } => len - cursor,
            Self::Reveal | Self::Settle => 1,
            Self::Done => 0,
        }
    }

    fn advance(
        &mut self,
        state: &PublicState,
        context: &HandContext,
    ) -> Result<PublicState, CountError> {
        match self {
            Self::Actions {
                actor,
                actions,
                cursor,
                ..
            } => {
                let next = apply(state, *actor, actions[*cursor])?;
                *cursor += 1;
                Ok(next)
            }
            Self::Reveal => {
                *self = Self::Done;
                Ok(reveal_next(state, context)?)
            }
            Self::Settle => {
                *self = Self::Done;
                Ok(settle(state, context)?)
            }
            Self::Done => Err(CountError::Invariant("no remaining edge")),
        }
    }
}

struct Frame {
    state: PublicState,
    key: Option<SuffixKey>,
    counts: TreeCounts,
    edges: Edges,
}

impl Frame {
    fn new(state: PublicState, menu: MenuId, key: Option<SuffixKey>) -> Result<Self, CountError> {
        let snapshot = state.snapshot();
        let mut counts = TreeCounts::default();
        let street = &mut counts.streets[street_index(snapshot.street)];
        street.histories = Count(1);
        let edges = match snapshot.phase {
            Phase::Betting { actor } => {
                let decision = menu.generate(&state, actor)?;
                let width = decision.actions().len();
                let active = snapshot.active.iter().filter(|&&live| live).count();
                let stage = price_increases(snapshot);
                street.betting.observe(width)?;
                street.by_actor[actor.index()].observe(width)?;
                street.by_active_players[active].observe(width)?;
                street
                    .by_price_increases
                    .get_mut(stage)
                    .ok_or(CountError::Invariant("price increases exceed v1 bound"))?
                    .observe(width)?;
                street.width[width] = Count(1);
                street.forced_transitions = Count(u128::from(width == 1));
                let mut actions = [Action::Fold; MAX_MENU_WIDTH];
                actions[..width].copy_from_slice(decision.actions());
                Edges::Actions {
                    actor,
                    actions,
                    len: width,
                    cursor: 0,
                }
            }
            Phase::Chance { .. } => {
                street.reveals = Count(1);
                street.forced_transitions = Count(1);
                Edges::Reveal
            }
            Phase::Showdown => {
                street.showdowns = Count(1);
                street.forced_transitions = Count(1);
                Edges::Settle
            }
            Phase::Terminal { .. } => {
                street.terminals = Count(1);
                Edges::Done
            }
        };
        Ok(Self {
            state,
            key,
            counts,
            edges,
        })
    }
}

/// Traverse from a bound production or checked fixture state. A memoized
/// suffix contributes independently for every path reaching it.
pub fn count_tree(
    root: PublicState,
    context: &HandContext,
    menu: MenuId,
    limits: SizeLimits,
    use_memo: bool,
) -> Result<CountReport, CountError> {
    let started = Instant::now();
    let mut memo = use_memo
        .then(|| Memo::new(limits.max_memo_bytes))
        .transpose()?;
    // At most six decisions before each increase, nine increases per street,
    // four streets, and four reveal/settle transitions in sixmax-v1.
    const MAX_FRAMES: usize = 6 * INCREASES * STREETS + STREETS + 1;
    let mut stack: Vec<Frame> = Vec::new();
    stack
        .try_reserve_exact(MAX_FRAMES)
        .map_err(|_| CountError::Allocation)?;
    let mut next = Some(root);
    let mut visited = Count(0);
    let mut expanded = Count(0);
    let mut hits = Count(0);
    let mut reason = None;
    let mut frontier = Count(0);
    let mut counts = TreeCounts::default();

    loop {
        if let Some(state) = next.take() {
            reason = if visited.0 >= u128::from(limits.max_nodes) {
                Some(StopReason::NodeBudget)
            } else if started.elapsed() >= Duration::from_secs(limits.max_seconds) {
                Some(StopReason::TimeBudget)
            } else {
                None
            };
            if reason.is_some() {
                frontier = Count(1);
                break;
            }
            visited.add(Count(1))?;
            let key = (use_memo && !state.snapshot().phase.is_terminal())
                .then(|| SuffixKey::new(state.snapshot(), menu));
            let hit = key.as_ref().and_then(|key| memo.as_ref()?.get(key));
            if let Some(cached) = hit {
                hits.add(Count(1))?;
                if let Some(parent) = stack.last_mut() {
                    parent.counts.append_child(cached)?;
                } else {
                    counts = cached.clone();
                }
            } else {
                expanded.add(Count(1))?;
                if stack.len() == MAX_FRAMES {
                    return Err(CountError::Invariant(
                        "tree depth exceeds v1 transition bound",
                    ));
                }
                stack.push(Frame::new(state, menu, key)?);
            }
        }

        let Some(frame) = stack.last_mut() else { break };
        if frame.edges.remaining() != 0 {
            next = Some(frame.edges.advance(&frame.state, context)?);
            continue;
        }

        let frame = stack
            .pop()
            .ok_or(CountError::Invariant("missing completed frame"))?;
        if let Some(parent) = stack.last_mut() {
            parent.counts.append_child(&frame.counts)?;
        } else {
            counts = frame.counts;
            break;
        }
        if let Some(key) = frame.key
            && let Some(cache) = &mut memo
            && !cache.insert(key, frame.counts)
        {
            reason = Some(StopReason::MemoBudget);
            break;
        }
    }

    // Merge the already-certified prefix of each unfinished ancestor once.
    // Remaining outgoing paths have never contributed any counts.
    while let Some(frame) = stack.pop() {
        frontier.add(Count(frame.edges.remaining() as u128))?;
        if let Some(parent) = stack.last_mut() {
            parent.counts.append_child(&frame.counts)?;
        } else {
            counts = frame.counts;
        }
    }

    Ok(CountReport {
        status: if reason.is_some() {
            "incomplete"
        } else {
            "complete"
        },
        reason,
        limits,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        visited,
        expanded,
        memo_hits: hits,
        memo_entries: Count(memo.as_ref().map_or(0, |cache| cache.len) as u128),
        memo_bytes: memo.as_ref().map_or(0, Memo::bytes),
        frontier,
        counts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rinnegan_cards::deal;
    use rinnegan_game::{Chips, RawRules, RoundFixture, ValidatedRules, legal_actions};

    fn rules() -> ValidatedRules {
        toml::from_str::<RawRules>(include_str!("../../../configs/rules/sixmax-v1.toml"))
            .unwrap()
            .validate()
            .unwrap()
    }

    fn from_snapshot(
        snapshot: &Snapshot,
        last_acted_price: [Option<Chips>; SEAT_COUNT],
    ) -> PublicState {
        let Phase::Betting { actor } = snapshot.phase else {
            panic!("betting fixture expected");
        };
        PublicState::from_round_fixture(
            &rules(),
            RoundFixture {
                street: snapshot.street,
                actor,
                board: snapshot.board.clone(),
                stacks: snapshot.stacks,
                commitments: snapshot.commitments,
                street_paid: snapshot.street_paid,
                active: snapshot.active,
                price: snapshot.price,
                last_full_increment: snapshot.last_full_increment,
                pending: snapshot.pending,
                last_acted_price,
            },
        )
        .unwrap()
    }

    #[test]
    fn suffix_distinguishes_reopening_and_menu_stage() {
        let private = deal(17, 0);
        let fixture = PublicState::from_round_fixture(
            &rules(),
            RoundFixture {
                street: Street::Flop,
                actor: Seat::Sb,
                board: private.board()[..3].to_vec(),
                stacks: [10_000, 10_000, 40, 10_000, 10_000, 10_000].map(Chips::new),
                commitments: [0, 0, 9960, 0, 0, 0].map(Chips::new),
                street_paid: [Chips::ZERO; SEAT_COUNT],
                active: [true; SEAT_COUNT],
                price: Chips::ZERO,
                last_full_increment: Chips::new(100),
                pending: [true; SEAT_COUNT],
                last_acted_price: [None; SEAT_COUNT],
            },
        )
        .unwrap();
        let checked = apply(&fixture, Seat::Sb, Action::Check).unwrap();
        let mut locked = apply(&checked, Seat::Bb, Action::RaiseTo(Chips::new(40))).unwrap();
        for actor in [Seat::Utg, Seat::Hj] {
            locked = apply(&locked, actor, Action::Call).unwrap();
        }
        for actor in [Seat::Co, Seat::Btn] {
            locked = apply(&locked, actor, Action::Fold).unwrap();
        }
        let snapshot = locked.snapshot();
        // Preserve all chip and turn descriptors, change only whether SB
        // has already acted at zero. Use fresh checked fixtures for both.
        let locked = from_snapshot(snapshot, snapshot.last_acted_price);
        let mut faced = snapshot.last_acted_price;
        faced[Seat::Sb.index()] = None;
        let reopened = from_snapshot(snapshot, faced);
        assert!(!legal_actions(&locked, Seat::Sb).unwrap().reopen);
        assert!(legal_actions(&reopened, Seat::Sb).unwrap().reopen);
        let menu = MenuId::WideV1;
        assert_ne!(
            SuffixKey::new(locked.snapshot(), menu),
            SuffixKey::new(reopened.snapshot(), menu)
        );
        assert_ne!(
            menu.generate(&locked, Seat::Sb).unwrap().actions(),
            menu.generate(&reopened, Seat::Sb).unwrap().actions()
        );

        // Recreate an actual twice-raised flop as a checked round fixture
        // with the identical chip state but no preceding action history.
        let flop = PublicState::from_round_fixture(
            &rules(),
            RoundFixture {
                street: Street::Flop,
                actor: Seat::Sb,
                board: private.board()[..3].to_vec(),
                stacks: [10_000, 9950, 9900, 10_000, 10_000, 10_000].map(Chips::new),
                commitments: [0, 50, 100, 0, 0, 0].map(Chips::new),
                street_paid: [Chips::ZERO; SEAT_COUNT],
                active: [true; SEAT_COUNT],
                price: Chips::ZERO,
                last_full_increment: Chips::new(100),
                pending: [true; SEAT_COUNT],
                last_acted_price: [None; SEAT_COUNT],
            },
        )
        .unwrap();
        let opened = apply(&flop, Seat::Sb, Action::RaiseTo(Chips::new(150))).unwrap();
        let capped = apply(&opened, Seat::Bb, Action::RaiseTo(Chips::new(600))).unwrap();
        let snapshot = capped.snapshot();
        let uncapped = from_snapshot(snapshot, snapshot.last_acted_price);
        assert_eq!(price_increases(snapshot), 2);
        assert_ne!(
            SuffixKey::new(snapshot, menu),
            SuffixKey::new(uncapped.snapshot(), menu)
        );
        assert_ne!(
            menu.generate(&capped, Seat::Utg).unwrap().actions(),
            menu.generate(&uncapped, Seat::Utg).unwrap().actions()
        );
        assert_ne!(
            SuffixKey::new(snapshot, menu),
            SuffixKey::new(snapshot, MenuId::SmallV1)
        );
    }
}
