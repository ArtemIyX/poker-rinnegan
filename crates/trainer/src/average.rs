//! Independent preflop own-reach sampling on committed f64 regret policies.
use std::{
    io::{Read, Write},
    mem::{size_of, size_of_val},
    time::Instant,
};

use rinnegan_abstraction::{MAX_MENU_WIDTH, MenuId};
use rinnegan_cards::Stream;
use rinnegan_cfr::sample::choose_weighted;
use rinnegan_game::{Action, Phase, PublicEvent, PublicState, Seat, Street, apply};
use rinnegan_store::{
    RegretFormat, RegretView,
    arena::{FrozenStoreView, ProbeStats},
};
use serde::Serialize;

use crate::{
    DecisionKey, PathEdge, RunLimits, TrainError, adapter, digest,
    micro_io::CodecError,
    resident::{ResidentRun, action_token, capacity, to_key},
    serial::regret_policy,
};

pub const PF_POLICY_ID: &str = "pf-sampled-v1";
pub const PF_RNG_CONTRACT: &str =
    "rinnegan-pf-average-stream-v1/blake3-seed-le-boundary-le-seat-u8-class-u16-le/chacha12/unit53";
pub const PF_WALKS: usize = 6 * 169;
const MAGIC: &[u8; 8] = b"RNGPFA01";
const ALLOCATION_ALLOWANCE: usize = 32;
const MAX_EXACT_COUNT: u64 = 1 << 53;

#[derive(Debug, PartialEq)]
pub struct AverageRow {
    pub key: DecisionKey,
    pub actions: Vec<Action>,
    pub numerators: Vec<f64>,
    pub arrivals: u64,
}

impl AverageRow {
    pub fn probabilities(&self) -> Vec<f64> {
        self.numerators
            .iter()
            .map(|probability| probability / self.arrivals as f64)
            .collect()
    }

    fn dynamic_bytes(&self) -> usize {
        ALLOCATION_ALLOWANCE * 3
            + self.key.path.capacity() * size_of::<PathEdge>()
            + self.actions.capacity() * size_of::<Action>()
            + self.numerators.capacity() * size_of::<f64>()
    }

    fn validate(&self, completed: u64) -> Result<(), TrainError> {
        if self.key.street != Street::Preflop
            || self.arrivals == 0
            || self.arrivals > completed
            || self.arrivals > MAX_EXACT_COUNT
            || !(2..=MAX_MENU_WIDTH).contains(&self.actions.len())
            || self.numerators.len() != self.actions.len()
            || self
                .numerators
                .iter()
                .any(|value| !value.is_finite() || !(0.0..=self.arrivals as f64).contains(value))
        {
            return Err(TrainError::Invalid("preflop average row"));
        }
        let mass = self.numerators.iter().sum::<f64>() / self.arrivals as f64;
        if (mass - 1.0).abs() > 1e-12 {
            return Err(TrainError::Numeric("preflop average row mass"));
        }
        Ok(())
    }

    /// The new row represents exactly one arrival in a later sweep.
    fn prepend(&mut self, earlier: &Self, completed: u64) -> Result<(), TrainError> {
        if self.actions != earlier.actions || self.arrivals != 1 {
            return Err(TrainError::Invalid("preflop average actions"));
        }
        self.arrivals = earlier
            .arrivals
            .checked_add(1)
            .ok_or(TrainError::Numeric("preflop average arrivals"))?;
        for (next, prior) in self.numerators.iter_mut().zip(&earlier.numerators) {
            let chronological = *prior + *next;
            *next = chronological;
        }
        self.validate(completed)
    }
}

#[derive(Debug, Default)]
pub struct PreflopAverage {
    rows: Vec<AverageRow>,
    completed_sweeps: u64,
    dynamic_bytes: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SweepReport {
    pub walks: usize,
    pub nodes_visited: u64,
    pub arrived_rows: usize,
    pub averaging_only_rows: usize,
    pub new_rows: usize,
    pub retained_rows: usize,
    pub retained_bytes: usize,
    pub peak_bytes: usize,
    pub wall_nanos: u128,
    pub worker_cpu_nanos: Option<u64>,
}

fn add_bytes(a: usize, b: usize) -> Result<usize, TrainError> {
    a.checked_add(b)
        .ok_or(TrainError::Limit("preflop averaging bytes"))
}

fn copy_slice<T: Copy>(values: &[T]) -> Result<Vec<T>, TrainError> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(values.len())
        .map_err(|_| TrainError::Limit("preflop averaging allocation"))?;
    result.extend_from_slice(values);
    Ok(result)
}

fn codec(error: CodecError) -> TrainError {
    match error {
        CodecError::Train(error) => error,
        CodecError::Io(error) => TrainError::Io(error),
        CodecError::Invalid(message) => TrainError::Invalid(message),
        CodecError::Allocation => TrainError::Limit("preflop averaging codec allocation"),
    }
}

fn read_u64(reader: &mut impl Read) -> Result<u64, TrainError> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_numerators(reader: &mut impl Read, count: usize) -> Result<Vec<f64>, TrainError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| TrainError::Limit("preflop numerator allocation"))?;
    for _ in 0..count {
        values.push(f64::from_bits(read_u64(reader)?));
    }
    Ok(values)
}

struct Grant {
    fixed_bytes: usize,
    limit: usize,
    peak: usize,
}

impl Grant {
    fn admit(&mut self, variable: usize) -> Result<(), TrainError> {
        let total = add_bytes(self.fixed_bytes, variable)?;
        capacity("average", total, self.limit)?;
        self.peak = self.peak.max(total);
        Ok(())
    }
}

impl PreflopAverage {
    pub fn rows(&self) -> &[AverageRow] {
        &self.rows
    }

    pub fn completed_sweeps(&self) -> u64 {
        self.completed_sweeps
    }

    pub fn charged_bytes(&self) -> usize {
        self.rows.capacity() * size_of::<AverageRow>() + self.dynamic_bytes + size_of::<Self>()
    }

    // Before reserving a new vector, account for the original allocation still
    // resident during a possible reallocation.
    fn reserve_row(&mut self, grant: &mut Grant, dynamic: usize) -> Result<(), TrainError> {
        grant.admit(add_bytes(self.charged_bytes(), dynamic)?)?;
        if self.rows.len() == self.rows.capacity() {
            let new_capacity = self
                .rows
                .capacity()
                .max(128)
                .checked_mul(2)
                .ok_or(TrainError::Limit("preflop row capacity"))?;
            let old_charge = add_bytes(self.charged_bytes(), dynamic)?;
            let spare = grant
                .limit
                .checked_sub(add_bytes(old_charge, grant.fixed_bytes)?)
                .ok_or(TrainError::Limit("preflop row capacity"))?;
            let new_capacity = new_capacity.min(spare / size_of::<AverageRow>());
            if new_capacity <= self.rows.len() {
                let need = add_bytes(old_charge, (self.rows.len() + 1) * size_of::<AverageRow>())?;
                return grant.admit(need);
            }
            grant.admit(add_bytes(
                old_charge,
                new_capacity * size_of::<AverageRow>(),
            )?)?;
            self.rows
                .try_reserve_exact(new_capacity - self.rows.len())
                .map_err(|_| TrainError::Limit("preflop row allocation"))?;
        }
        grant.admit(add_bytes(self.charged_bytes(), dynamic)?)
    }

    fn add_row(
        &mut self,
        grant: &mut Grant,
        key: &DecisionKey,
        actions: &[Action],
        numerators: &[f64],
        arrivals: u64,
    ) -> Result<(), TrainError> {
        let dynamic = ALLOCATION_ALLOWANCE * 3
            + key.path.len() * size_of::<PathEdge>()
            + size_of_val(actions)
            + size_of_val(numerators);
        self.reserve_row(grant, dynamic)?;
        let row = AverageRow {
            key: DecisionKey {
                path: copy_slice(&key.path)?,
                street: key.street,
                actor: key.actor,
                bucket: key.bucket,
            },
            actions: copy_slice(actions)?,
            numerators: copy_slice(numerators)?,
            arrivals,
        };
        row.validate(self.completed_sweeps)?;
        self.push_row(grant, row)
    }

    fn push_row(&mut self, grant: &mut Grant, row: AverageRow) -> Result<(), TrainError> {
        let dynamic = row.dynamic_bytes();
        self.reserve_row(grant, dynamic)?;
        self.dynamic_bytes = add_bytes(self.dynamic_bytes, dynamic)?;
        self.rows.push(row);
        Ok(())
    }

    /// New independent unit-weight sweep, without mutating the old accumulator or
    /// frozen training table. Each seat/class walk has disjoint decision keys.
    /// The callback is a cancellation/failure boundary before each walk.
    pub fn stage_sweep(
        &self,
        run: &ResidentRun,
        budget: usize,
        before_walk: impl FnMut(Seat, u16) -> Result<(), TrainError>,
    ) -> Result<(Self, SweepReport), TrainError> {
        self.stage_sweep_ordered(run, budget, false, before_walk)
    }

    fn stage_sweep_ordered(
        &self,
        run: &ResidentRun,
        budget: usize,
        reverse: bool,
        mut before_walk: impl FnMut(Seat, u16) -> Result<(), TrainError>,
    ) -> Result<(Self, SweepReport), TrainError> {
        if !run.is_r1()
            || !run.learning_variant().is_r1()
            || run.regret_format() != RegretFormat::F64
            || run.next_pass() == 0
            || !run.next_pass().is_multiple_of(run.epoch_passes())
        {
            return Err(TrainError::Invalid(
                "preflop averaging requires a committed f64 R1 boundary",
            ));
        }
        let completed = self
            .completed_sweeps
            .checked_add(1)
            .filter(|value| *value <= MAX_EXACT_COUNT)
            .ok_or(TrainError::Numeric("preflop average sweep count"))?;
        let started = Instant::now();
        let cpu_started = rinnegan_platform::sample().ok();
        let rules = adapter::reference_rules()?;
        if run.identity().rules != *rules.fingerprint().as_bytes()
            || run.identity().menu != *MenuId::SmallV1.digest().as_bytes()
        {
            return Err(TrainError::Invalid(
                "preflop averaging rules or menu identity",
            ));
        }
        let limits = run.limits();
        let scratch = traversal_bytes(limits.max_path)?;
        let mut grant = Grant {
            fixed_bytes: add_bytes(self.charged_bytes(), scratch)?,
            limit: budget,
            peak: 0,
        };
        let mut next = Self {
            completed_sweeps: completed,
            ..Self::default()
        };
        grant.admit(next.charged_bytes())?;
        let mut report = SweepReport::default();
        let mut path = Vec::new();
        path.try_reserve_exact(limits.max_path)
            .map_err(|_| TrainError::Limit("preflop traversal path"))?;
        let frozen = run.store().frozen_view();
        for walk_id in 0..PF_WALKS {
            let pair = if reverse {
                PF_WALKS - 1 - walk_id
            } else {
                walk_id
            };
            let target = Seat::ORDER[pair / 169];
            let class = (pair % 169) as u16;
            before_walk(target, class)?;
            let mut walk = Walk {
                frozen: &frozen,
                target,
                class,
                max_path: limits.max_path,
                stream: Stream::preflop_average(
                    run.identity().seed,
                    run.next_pass(),
                    target.index() as u8,
                    class,
                ),
                lookup: ProbeStats::default(),
                next: &mut next,
                grant: &mut grant,
                report: &mut report,
            };
            walk.visit(PublicState::new(&rules)?, &mut path)?;
            report.walks += 1;
        }
        report.arrived_rows = next.rows.len();

        // Unstable sort is deterministic for unique keys and allocates no
        // sorting buffer. Do not normalize subsets before adding a sample.
        next.rows.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        if next
            .rows
            .windows(2)
            .any(|window| window[0].key == window[1].key)
        {
            return Err(TrainError::Invalid("duplicate sampled information set"));
        }
        let sampled = next.rows.len();
        let mut index = 0;
        let mut matched = 0;
        for previous in &self.rows {
            while index < sampled && next.rows[index].key < previous.key {
                index += 1;
            }
            if index < sampled && next.rows[index].key == previous.key {
                next.rows[index].prepend(previous, completed)?;
                matched += 1;
            } else {
                next.add_row(
                    &mut grant,
                    &previous.key,
                    &previous.actions,
                    &previous.numerators,
                    previous.arrivals,
                )?;
            }
        }
        next.rows.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        report.new_rows = sampled - matched;
        report.retained_rows = next.rows.len();
        report.retained_bytes = next.charged_bytes();
        report.peak_bytes = grant.peak;
        report.wall_nanos = started.elapsed().as_nanos();
        report.worker_cpu_nanos = cpu_started
            .zip(rinnegan_platform::sample().ok())
            .and_then(|(start, end)| end.cpu_nanos.checked_sub(start.cpu_nanos));
        Ok((next, report))
    }

    /// Canonical bounded binary representation. Caller supplies outer file
    /// checksum and manifest provenance; this payload records integer arrivals.
    pub fn write(&self, mut writer: impl Write) -> Result<(), TrainError> {
        writer.write_all(MAGIC)?;
        writer.write_all(&self.completed_sweeps.to_le_bytes())?;
        writer.write_all(&(self.rows.len() as u64).to_le_bytes())?;
        for row in &self.rows {
            row.validate(self.completed_sweeps)?;
            digest::write_key(&mut writer, &row.key).map_err(codec)?;
            digest::write_actions(&mut writer, &row.actions).map_err(codec)?;
            writer.write_all(&row.arrivals.to_le_bytes())?;
            for value in &row.numerators {
                writer.write_all(&value.to_bits().to_le_bytes())?;
            }
        }
        Ok(())
    }

    pub fn read(
        reader: impl Read,
        budget: usize,
        max_path: usize,
        completed_sweeps: u64,
    ) -> Result<Self, TrainError> {
        Self::read_with_peak(reader, budget, max_path, completed_sweeps).map(|(average, _)| average)
    }

    pub fn read_with_peak(
        mut reader: impl Read,
        budget: usize,
        max_path: usize,
        completed_sweeps: u64,
    ) -> Result<(Self, usize), TrainError> {
        let mut magic = [0; 8];
        reader.read_exact(&mut magic)?;
        if &magic != MAGIC
            || read_u64(&mut reader)? != completed_sweeps
            || completed_sweeps > MAX_EXACT_COUNT
            || max_path == 0
            || max_path > 244
        {
            return Err(TrainError::Invalid("preflop accumulator identity"));
        }
        let count = usize::try_from(read_u64(&mut reader)?)
            .map_err(|_| TrainError::Limit("preflop accumulator rows"))?;
        if (completed_sweeps == 0) != (count == 0) {
            return Err(TrainError::Invalid("preflop accumulator row count"));
        }
        let limits = RunLimits {
            max_path,
            ..RunLimits::default()
        };
        let rules = adapter::reference_rules()?;
        let mut grant = Grant {
            fixed_bytes: traversal_bytes(max_path)?,
            limit: budget,
            peak: 0,
        };
        let mut result = Self {
            completed_sweeps,
            ..Self::default()
        };
        let minimum = count
            .checked_mul(size_of::<AverageRow>())
            .ok_or(TrainError::Limit("preflop accumulator rows"))?;
        grant.admit(add_bytes(result.charged_bytes(), minimum)?)?;
        result
            .rows
            .try_reserve_exact(count)
            .map_err(|_| TrainError::Limit("preflop accumulator row allocation"))?;
        grant.admit(result.charged_bytes())?;
        for _ in 0..count {
            let key = digest::read_key(&mut reader, &limits).map_err(codec)?;
            let actions = digest::read_actions(&mut reader).map_err(codec)?;
            let arrivals = read_u64(&mut reader)?;
            let numerators = read_numerators(&mut reader, actions.len())?;
            let row = AverageRow {
                key,
                actions,
                numerators,
                arrivals,
            };
            row.validate(completed_sweeps)?;
            if result.rows.last().is_some_and(|last| last.key >= row.key) {
                return Err(TrainError::Invalid("preflop accumulator key order"));
            }
            adapter::validate_key_and_actions(&row.key, &row.actions, &rules)?;
            result.push_row(&mut grant, row)?;
        }
        let mut trailing = [0];
        if reader.read(&mut trailing)? != 0 {
            return Err(TrainError::Invalid("preflop accumulator trailing data"));
        }
        Ok((result, grant.peak))
    }
}

// Conservative charge for recursion stack, transient state clones and their
// independently allocated public histories (up to twice depth when growing a
// cloned vector), plus key/layout/policy scratch and codec replay.
fn traversal_bytes(max_path: usize) -> Result<usize, TrainError> {
    let depth = add_bytes(max_path, 2)?;
    let history = depth
        .checked_mul(size_of::<PublicEvent>() * 2)
        .ok_or(TrainError::Limit("preflop traversal bytes"))?;
    let frame = add_bytes(history, size_of::<PublicState>() + 512)?;
    let stack = depth
        .checked_mul(frame)
        .ok_or(TrainError::Limit("preflop traversal bytes"))?;
    add_bytes(stack, 64 * 1024)
}

struct Walk<'a, 'b> {
    frozen: &'a FrozenStoreView<'a>,
    target: Seat,
    class: u16,
    max_path: usize,
    stream: Stream,
    lookup: ProbeStats,
    next: &'b mut PreflopAverage,
    grant: &'b mut Grant,
    report: &'b mut SweepReport,
}

impl Walk<'_, '_> {
    fn descend(
        &mut self,
        state: &PublicState,
        actor: Seat,
        action: Action,
        ordinal: usize,
        path: &mut Vec<PathEdge>,
    ) -> Result<(), TrainError> {
        capacity("averaging path depth", path.len() + 1, self.max_path)?;
        path.push(PathEdge::ActionOrdinal(ordinal as u8));
        let result = self.visit(apply(state, actor, action)?, path);
        path.pop();
        result
    }

    fn visit(&mut self, state: PublicState, path: &mut Vec<PathEdge>) -> Result<(), TrainError> {
        self.report.nodes_visited = self
            .report
            .nodes_visited
            .checked_add(1)
            .ok_or(TrainError::Numeric("preflop node count"))?;
        let Phase::Betting { actor } = state.snapshot().phase else {
            // Terminal, or preflop betting closed and chance is next.
            return Ok(());
        };
        let menu = MenuId::SmallV1.generate(&state, actor)?;
        let actions = menu.actions();
        if menu.is_forced() {
            return self.descend(&state, actor, actions[0], 0, path);
        }
        if actor != self.target {
            for (ordinal, action) in actions.iter().copied().enumerate() {
                self.descend(&state, actor, action, ordinal, path)?;
            }
            return Ok(());
        }

        let key = DecisionKey {
            path: copy_slice(path)?,
            street: Street::Preflop,
            actor,
            bucket: self.class,
        };
        let logical_key = to_key(&key);
        let tokens: Vec<_> = actions.iter().copied().map(action_token).collect();
        let regrets = self.frozen.read(&logical_key, &tokens, &mut self.lookup)?;
        let probability = match regrets {
            Some(values) => regret_policy(RegretView::F64(values))?,
            None => {
                self.report.averaging_only_rows = self
                    .report
                    .averaging_only_rows
                    .checked_add(1)
                    .ok_or(TrainError::Numeric("averaging-only row count"))?;
                vec![1.0 / actions.len() as f64; actions.len()]
            }
        };
        let uniform = (self.stream.next_u64() >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0);
        let ordinal = choose_weighted(&probability, uniform)?;
        self.next
            .add_row(self.grant, &key, actions, &probability, 1)?;
        self.descend(&state, actor, actions[ordinal], ordinal, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RunIdentity;
    use rinnegan_cfr::{
        Action as TinyAction, Deal, Game, InfoKey, InfoRow, Node, Rank, full::FullTreeTrainer,
    };
    use rinnegan_store::ResidentLimits;

    #[test]
    fn own_reach_oracle() {
        let row = |history, actions| InfoRow {
            key: InfoKey {
                actor: 0,
                private_rank: Rank::Jack,
                public_rank: None,
                history,
            },
            actions,
        };
        let game = Game::new(
            2,
            vec![
                row(
                    vec![],
                    vec![
                        TinyAction::Check,
                        TinyAction::Bet,
                        TinyAction::Call,
                        TinyAction::Fold,
                    ],
                ),
                row(
                    vec![TinyAction::Check],
                    vec![TinyAction::Fold, TinyAction::Call],
                ),
            ],
            vec![
                Node::Terminal([0.0; 3]),
                Node::Decision {
                    row: 1,
                    children: vec![0, 0],
                },
                Node::Decision {
                    row: 0,
                    children: vec![1, 0, 0, 0],
                },
            ],
            vec![Deal {
                root: 2,
                probability: 1.0,
                private: [Rank::Jack, Rank::Queen, Rank::Jack],
                public: None,
                physical: [0, 1, u8::MAX],
            }],
        )
        .unwrap();
        let mut oracle = FullTreeTrainer::new(&game);
        let policy = oracle.profile().unwrap();
        oracle.iterate().unwrap();
        let mut numerator = [0.0; 2];
        let mut denominator = 0.0;
        // Enumerate the equiprobable scripted root draws. Absent trace visits
        // contribute zero, and actual arrivals add a complete distribution.
        for draw in [0.125, 0.375, 0.625, 0.875] {
            if choose_weighted(policy.row(0), draw).unwrap() == 0 {
                for (value, probability) in numerator.iter_mut().zip(policy.row(1)) {
                    *value += 0.25 * probability;
                }
                denominator += 0.25;
            }
        }
        assert_eq!(denominator, oracle.average().denominators()[1]);
        assert_eq!(numerator, oracle.average().numerators()[1].as_slice());

        let mut expected = [0.0; 2];
        for draw in [0.125, 0.375, 0.625, 0.875] {
            if choose_weighted(policy.row(0), draw).unwrap() == 0 {
                for (sum, p) in expected.iter_mut().zip([0.6, 0.4]) {
                    *sum += 0.25 * p;
                }
            }
        }
        assert!((expected[0] - 0.15_f64).abs() <= 1e-10);
        assert!((expected[1] - 0.10_f64).abs() <= 1e-10);
        assert_eq!(denominator, 0.25);
    }

    #[test]
    fn opponent_mass_and_hidden_histories_do_not_change_own_reach() {
        let own = |history, actions| InfoRow {
            key: InfoKey {
                actor: 0,
                private_rank: Rank::Jack,
                public_rank: None,
                history,
            },
            actions,
        };
        let opponent = |private_rank| InfoRow {
            key: InfoKey {
                actor: 1,
                private_rank,
                public_rank: None,
                history: vec![TinyAction::Check],
            },
            actions: vec![TinyAction::Bet, TinyAction::Call],
        };
        let deal = |root, rank, physical| Deal {
            root,
            probability: 0.5,
            private: [Rank::Jack, rank, Rank::Jack],
            public: None,
            physical: [0, physical, u8::MAX],
        };
        let game = Game::new(
            2,
            vec![
                own(
                    vec![],
                    vec![
                        TinyAction::Check,
                        TinyAction::Bet,
                        TinyAction::Call,
                        TinyAction::Fold,
                    ],
                ),
                own(
                    vec![TinyAction::Check, TinyAction::Bet],
                    vec![TinyAction::Fold, TinyAction::Call],
                ),
                own(
                    vec![TinyAction::Check, TinyAction::Call],
                    vec![TinyAction::Fold, TinyAction::Call],
                ),
                opponent(Rank::Queen),
                opponent(Rank::King),
            ],
            vec![
                Node::Terminal([0.0; 3]),
                Node::Terminal([-1.0, 1.0, 0.0]),
                Node::Terminal([1.0, -1.0, 0.0]),
                Node::Decision {
                    row: 1,
                    children: vec![1, 1],
                },
                Node::Decision {
                    row: 2,
                    children: vec![2, 2],
                },
                Node::Decision {
                    row: 3,
                    children: vec![3, 4],
                },
                Node::Decision {
                    row: 4,
                    children: vec![3, 4],
                },
                Node::Decision {
                    row: 0,
                    children: vec![5, 0, 0, 0],
                },
                Node::Decision {
                    row: 0,
                    children: vec![6, 0, 0, 0],
                },
            ],
            vec![deal(7, Rank::Queen, 2), deal(8, Rank::King, 4)],
        )
        .unwrap();
        let mut oracle = FullTreeTrainer::new(&game);
        let mut sums = [[0.0; 2]; 2];
        let mut weights = [0.0; 2];
        let mut ordinary_visits = [0.0; 2];
        for iteration in 0..2 {
            let strategy = oracle.profile().unwrap();
            assert_eq!(strategy.row(0), [0.25; 4]);
            let opponent_mass = strategy.row(3);
            assert_eq!(opponent_mass, strategy.row(4));
            if iteration == 0 {
                assert_eq!(opponent_mass, [0.5; 2]);
            } else {
                assert_eq!(opponent_mass, [1.0, 0.0]);
            }
            // Conditional on a visible target class, scripted samples reach
            // both opponent branches independently of their sampling mass.
            // Hidden opponent ranks do not multiply a target row's own reach.
            for draw in [0.125, 0.375, 0.625, 0.875] {
                if choose_weighted(strategy.row(0), draw).unwrap() == 0 {
                    for branch in 0..2 {
                        for (sum, p) in sums[branch].iter_mut().zip(strategy.row(branch + 1)) {
                            *sum += 0.25 * p;
                        }
                        weights[branch] += 0.25;
                        ordinary_visits[branch] += 0.25 * opponent_mass[branch];
                    }
                }
            }
            oracle.iterate().unwrap();
        }
        for branch in 0..2 {
            assert_eq!(oracle.average().denominators()[branch + 1], weights[branch]);
            assert_eq!(oracle.average().numerators()[branch + 1], sums[branch]);
        }
        assert_eq!(weights, [0.5; 2]);
        assert_eq!(ordinary_visits, [0.375, 0.125]);
        assert_ne!(ordinary_visits, weights);
    }

    #[test]
    fn preflop_accumulator_round_trip() {
        let rules = adapter::reference_rules().unwrap();
        let state = PublicState::new(&rules).unwrap();
        let menu = MenuId::SmallV1.generate(&state, Seat::Utg).unwrap();
        let key = DecisionKey {
            path: Vec::new(),
            street: Street::Preflop,
            actor: Seat::Utg,
            bucket: 42,
        };
        let mut data = PreflopAverage {
            completed_sweeps: 1,
            ..PreflopAverage::default()
        };
        let mut grant = Grant {
            fixed_bytes: 0,
            limit: 1 << 20,
            peak: 0,
        };
        let probabilities = vec![1.0 / menu.actions().len() as f64; menu.actions().len()];
        data.add_row(&mut grant, &key, menu.actions(), &probabilities, 1)
            .unwrap();
        let mut encoded = Vec::new();
        data.write(&mut encoded).unwrap();
        let recovered = PreflopAverage::read(encoded.as_slice(), 64 << 20, 244, 1).unwrap();
        assert_eq!(recovered.rows(), data.rows());
        assert_eq!(recovered.completed_sweeps(), 1);
        assert!(PreflopAverage::read(encoded.as_slice(), 0, 244, 1).is_err());
        assert!(PreflopAverage::read(encoded.as_slice(), 64 << 20, 244, 2).is_err());
        encoded.push(0);
        assert!(PreflopAverage::read(encoded.as_slice(), 64 << 20, 244, 1).is_err());
    }

    #[test]
    #[ignore = "release-only full-size sweep evidence; runs three committed samples"]
    fn three_committed_sweeps() {
        use rinnegan_abstraction::artifact::{ArtifactSpec, build_artifact};
        use std::io::{BufReader, BufWriter, Seek, SeekFrom};
        const BUDGET: usize = 2 << 30;
        let rules = adapter::reference_rules().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let model = build_artifact(
            &directory.path().join("cards/manifest.json"),
            ArtifactSpec {
                seed: 17,
                buckets: [4; 3],
                training_count: 128,
                held_out_count: 32,
                card_budget_bytes: 32 << 20,
            },
        )
        .unwrap();
        let identity = RunIdentity {
            experiment: *blake3::hash(crate::epoch::R1_CONTRACT.as_bytes()).as_bytes(),
            rules: *rules.fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            artifact: model.identity(),
            seed: 17,
            stop_after_passes: 288,
        };
        let mut run =
            ResidentRun::new_r1(identity, RunLimits::default(), ResidentLimits::micro_r1())
                .unwrap();
        let mut average = PreflopAverage::default();
        for boundary in [96, 192, 288] {
            run.run_epoch(&rules, &model, 16).unwrap();
            assert_eq!(run.next_pass(), boundary);
            let digest = run.logical_digest().unwrap();
            let mut scheduled = std::collections::BTreeSet::new();
            let (next, receipt) = average
                .stage_sweep(&run, BUDGET, |seat, class| {
                    assert!(scheduled.insert((seat.index(), class)));
                    Ok(())
                })
                .unwrap();
            assert_eq!(receipt.walks, PF_WALKS);
            assert_eq!(scheduled.len(), PF_WALKS);
            assert!(receipt.peak_bytes <= BUDGET);
            assert_eq!(digest, run.logical_digest().unwrap());
            println!("boundary {boundary}: {receipt:?}");

            let mut written_digest = blake3::Hasher::new();
            next.write(&mut written_digest).unwrap();
            if boundary == 96 {
                let (reversed, _) = average
                    .stage_sweep_ordered(&run, BUDGET, true, |_, _| Ok(()))
                    .unwrap();
                assert_eq!(reversed.rows(), next.rows());
            }
            average = next;
            if boundary != 288 {
                let mut storage = tempfile::tempfile().unwrap();
                let mut writer = BufWriter::with_capacity(64 << 10, &mut storage);
                average.write(&mut writer).unwrap();
                writer.flush().unwrap();
                drop(writer);
                let samples = average.completed_sweeps();
                drop(average);
                storage.seek(SeekFrom::Start(0)).unwrap();
                let started = Instant::now();
                average = PreflopAverage::read(
                    BufReader::with_capacity(64 << 10, &mut storage),
                    BUDGET,
                    244,
                    samples,
                )
                .unwrap();
                let mut restored_digest = blake3::Hasher::new();
                average.write(&mut restored_digest).unwrap();
                assert_eq!(restored_digest.finalize(), written_digest.finalize());
                println!("restore boundary {boundary}: {:?}", started.elapsed());
            }
        }
        assert_eq!(average.completed_sweeps(), 3);
    }

    #[test]
    fn sample_walk_cost() {
        // A single representative class for every seat against empty frozen
        // regrets, with all opponent menu branches and no card assignment.
        let rules = adapter::reference_rules().unwrap();
        let identity = RunIdentity {
            experiment: [0; 32],
            rules: *rules.fingerprint().as_bytes(),
            menu: *MenuId::SmallV1.digest().as_bytes(),
            artifact: [0; 32],
            seed: 17,
            stop_after_passes: 288,
        };
        let run = ResidentRun::new_r1(identity, RunLimits::default(), ResidentLimits::micro_r1())
            .unwrap();
        let frozen = run.store().frozen_view();
        let mut next = PreflopAverage {
            completed_sweeps: 1,
            ..PreflopAverage::default()
        };
        let mut grant = Grant {
            fixed_bytes: traversal_bytes(244).unwrap(),
            limit: 2 << 30,
            peak: 0,
        };
        let mut report = SweepReport::default();
        for target in Seat::ORDER {
            let mut walk = Walk {
                frozen: &frozen,
                target,
                class: 0,
                max_path: 244,
                stream: Stream::preflop_average(17, 96, target.index() as u8, 0),
                lookup: ProbeStats::default(),
                next: &mut next,
                grant: &mut grant,
                report: &mut report,
            };
            walk.visit(
                PublicState::new(&rules).unwrap(),
                &mut Vec::with_capacity(244),
            )
            .unwrap();
        }
        next.rows.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        assert!(next.rows.windows(2).all(|pair| pair[0].key != pair[1].key));
        assert!(next.rows.iter().all(|row| row.arrivals == 1));
        println!(
            "representative class nodes {}, rows {}, retained {}, peak {}",
            report.nodes_visited,
            next.rows.len(),
            next.charged_bytes(),
            grant.peak
        );
    }
}
