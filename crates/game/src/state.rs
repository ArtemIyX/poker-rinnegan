use rinnegan_cards::{Card, Deal, validate_unique};
use serde::{Deserialize, Serialize};

use crate::betting::apply_action;
use crate::settle::{SettlementInput, settle_ledger, sum_chips};
use crate::{
    Action, ActionError, Chips, RulesFingerprint, SEAT_COUNT, Seat, Settlement, ValidatedRules,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Street {
    Preflop,
    Flop,
    Turn,
    River,
}

impl Street {
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::Preflop => Some(Self::Flop),
            Self::Flop => Some(Self::Turn),
            Self::Turn => Some(Self::River),
            Self::River => None,
        }
    }

    pub const fn visible_count(self) -> usize {
        match self {
            Self::Preflop => 0,
            Self::Flop => 3,
            Self::Turn => 4,
            Self::River => 5,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Phase {
    Betting { actor: Seat },
    Chance { next_street: Street },
    Showdown,
    Terminal { settlement: Box<Settlement> },
}

impl Phase {
    pub const fn actor(&self) -> Option<Seat> {
        match self {
            Self::Betting { actor } => Some(*actor),
            Self::Chance { .. } | Self::Showdown | Self::Terminal { .. } => None,
        }
    }

    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal { .. })
    }
}

/// A normalized action, with its recomputed payment and resulting street total.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionEvent {
    pub sequence: u32,
    pub street: Street,
    pub actor: Seat,
    pub action: Action,
    pub total_after_action: Chips,
    pub transfer: Chips,
}

/// Ordered public events. The hidden deal is never recorded here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PublicEvent {
    Action(ActionEvent),
    Reveal {
        sequence: u32,
        street: Street,
        board: Vec<Card>,
    },
    Settlement {
        sequence: u32,
        settlement: Box<Settlement>,
    },
}

impl PublicEvent {
    pub const fn sequence(&self) -> u32 {
        match self {
            Self::Action(event) => event.sequence,
            Self::Reveal { sequence, .. } | Self::Settlement { sequence, .. } => *sequence,
        }
    }
}

/// Serializable authoritative public snapshot, independent of the private context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub rules: RulesFingerprint,
    pub street: Street,
    pub phase: Phase,
    pub active: [bool; SEAT_COUNT],
    pub stacks: [Chips; SEAT_COUNT],
    /// Original payments, retained after settlement for the audit trail.
    pub commitments: [Chips; SEAT_COUNT],
    /// Original payments less unmatched refunds, including after settlement.
    pub net_commitments: [Chips; SEAT_COUNT],
    /// Net committed chips which have yet to be distributed.
    pub pot: Chips,
    pub history: Vec<PublicEvent>,
    pub board: Vec<Card>,
    pub street_paid: [Chips; SEAT_COUNT],
    pub price: Chips,
    pub last_full_increment: Chips,
    pub pending: [bool; SEAT_COUNT],
    /// None means yet to act on this street; Some(0) is an actual check.
    pub last_acted_price: [Option<Chips>; SEAT_COUNT],
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ContextBinding {
    deal_id: String,
    digest: [u8; 32],
}

/// Owns the trusted deal for the hand. It is not part of public state.
pub struct HandContext {
    binding: ContextBinding,
    deal: Deal,
}

impl HandContext {
    pub fn new(deal_id: impl Into<String>, deal: Deal) -> Result<Self, ActionError> {
        let deal_id = deal_id.into();
        if deal_id.is_empty() {
            return Err(ActionError::Invariant("deal reference must not be empty"));
        }
        let binding = ContextBinding {
            deal_id,
            digest: deal_digest(&deal),
        };
        Ok(Self { binding, deal })
    }

    pub fn deal_id(&self) -> &str {
        &self.binding.deal_id
    }

    pub const fn deal(&self) -> &Deal {
        &self.deal
    }
}

fn deal_digest(deal: &Deal) -> [u8; 32] {
    *blake3::hash(&deal.canonical_bytes()).as_bytes()
}

/// Inputs for a checked isolated street fixture. Production starts always post
/// blinds through PublicState::new or PublicState::with_context.
pub struct RoundFixture {
    pub street: Street,
    pub actor: Seat,
    pub board: Vec<Card>,
    pub stacks: [Chips; SEAT_COUNT],
    pub commitments: [Chips; SEAT_COUNT],
    pub street_paid: [Chips; SEAT_COUNT],
    pub active: [bool; SEAT_COUNT],
    pub price: Chips,
    pub last_full_increment: Chips,
    pub pending: [bool; SEAT_COUNT],
    pub last_acted_price: [Option<Chips>; SEAT_COUNT],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicState {
    initial_stacks: [Chips; SEAT_COUNT],
    minimum_increment: Chips,
    snapshot: Snapshot,
    binding: Option<ContextBinding>,
}

impl PublicState {
    /// Legacy unbound walk genesis. Chance transitions require a bound context.
    pub fn new(rules: &ValidatedRules) -> Result<Self, ActionError> {
        let initial_stacks = [Chips::new(rules.stack_chips()); SEAT_COUNT];
        let mut stacks = initial_stacks;
        let mut commitments = [Chips::ZERO; SEAT_COUNT];

        for (seat, blind) in [
            (Seat::Sb, rules.small_blind()),
            (Seat::Bb, rules.big_blind()),
        ] {
            let index = seat.index();
            let blind = Chips::new(blind);
            stacks[index] = stacks[index]
                .checked_sub(blind)
                .ok_or(ActionError::Arithmetic)?;
            commitments[index] = blind;
        }

        let minimum_increment = Chips::new(rules.big_blind());
        let state = Self {
            initial_stacks,
            minimum_increment,
            snapshot: Snapshot {
                rules: rules.fingerprint(),
                street: Street::Preflop,
                phase: Phase::Betting { actor: Seat::Utg },
                active: [true; SEAT_COUNT],
                stacks,
                commitments,
                net_commitments: commitments,
                pot: sum_chips(&commitments)?,
                history: Vec::new(),
                board: Vec::new(),
                street_paid: commitments,
                price: minimum_increment,
                last_full_increment: minimum_increment,
                pending: [true; SEAT_COUNT],
                last_acted_price: [None; SEAT_COUNT],
            },
            binding: None,
        };
        state.check_accounting()?;
        Ok(state)
    }

    pub fn with_context(
        rules: &ValidatedRules,
        context: &HandContext,
    ) -> Result<Self, ActionError> {
        let mut state = Self::new(rules)?;
        state.binding = Some(context.binding.clone());
        Ok(state)
    }

    pub fn from_round_fixture(
        rules: &ValidatedRules,
        fixture: RoundFixture,
    ) -> Result<Self, ActionError> {
        let state = Self {
            initial_stacks: [Chips::new(rules.stack_chips()); SEAT_COUNT],
            minimum_increment: Chips::new(rules.big_blind()),
            snapshot: Snapshot {
                rules: rules.fingerprint(),
                street: fixture.street,
                phase: Phase::Betting {
                    actor: fixture.actor,
                },
                active: fixture.active,
                stacks: fixture.stacks,
                commitments: fixture.commitments,
                net_commitments: fixture.commitments,
                pot: sum_chips(&fixture.commitments)?,
                history: Vec::new(),
                board: fixture.board,
                street_paid: fixture.street_paid,
                price: fixture.price,
                last_full_increment: fixture.last_full_increment,
                pending: fixture.pending,
                last_acted_price: fixture.last_acted_price,
            },
            binding: None,
        };
        state.check_accounting()?;
        Ok(state)
    }

    /// Checked isolated street fixture with a representative private deal.
    /// This does not bypass the production genesis or transition rules.
    pub fn from_bound_round_fixture(
        rules: &ValidatedRules,
        fixture: RoundFixture,
        context: &HandContext,
    ) -> Result<Self, ActionError> {
        let mut state = Self::from_round_fixture(rules, fixture)?;
        state.binding = Some(context.binding.clone());
        state.check_context(context)?;
        Ok(state)
    }

    pub const fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub const fn initial_stacks(&self) -> &[Chips; SEAT_COUNT] {
        &self.initial_stacks
    }

    pub fn utilities(&self) -> Result<Option<[i64; SEAT_COUNT]>, ActionError> {
        if let Phase::Terminal { settlement } = &self.snapshot.phase {
            Ok(Some(settlement.utilities))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn check_context(&self, context: &HandContext) -> Result<(), ActionError> {
        if self.binding.as_ref() != Some(&context.binding) {
            return Err(ActionError::ContextMismatch);
        }
        self.verify_deal(context.deal())
    }

    pub(crate) fn verify_deal(&self, deal: &Deal) -> Result<(), ActionError> {
        match &self.binding {
            Some(binding) if binding.digest != deal_digest(deal) => {
                return Err(ActionError::ContextMismatch);
            }
            None if self.snapshot.street != Street::Preflop => {
                return Err(ActionError::ContextMismatch);
            }
            _ => {}
        }
        if self.snapshot.board != deal.board()[..self.snapshot.street.visible_count()] {
            return Err(ActionError::ContextMismatch);
        }
        Ok(())
    }

    fn check_accounting(&self) -> Result<(), ActionError> {
        let snapshot = &self.snapshot;
        let stack_total = sum_chips(&snapshot.stacks)?;
        let initial_total = sum_chips(&self.initial_stacks)?;
        if stack_total.checked_add(snapshot.pot) != Some(initial_total) {
            return Err(ActionError::Invariant("chips are not conserved"));
        }
        if snapshot.board.len() != snapshot.street.visible_count()
            || validate_unique(&snapshot.board).is_err()
        {
            return Err(ActionError::Invariant("invalid visible board"));
        }
        if snapshot.active.iter().all(|&active| !active)
            || snapshot.last_full_increment < self.minimum_increment
            || snapshot.street_paid.iter().copied().max() != Some(snapshot.price)
        {
            return Err(ActionError::Invariant("invalid betting state"));
        }
        let net_total = sum_chips(&snapshot.net_commitments)?;
        if let Phase::Terminal { settlement } = &snapshot.phase {
            if snapshot.pot != Chips::ZERO
                || sum_chips(&settlement.awards)? != net_total
                || snapshot.stacks != settlement.final_stacks
                || snapshot.commitments != settlement.original_commitments
                || snapshot.net_commitments != settlement.net_commitments
            {
                return Err(ActionError::Invariant("unsettled or misallocated pot"));
            }
            for index in 0..SEAT_COUNT {
                if snapshot.net_commitments[index].checked_add(settlement.refunds[index])
                    != Some(snapshot.commitments[index])
                    || snapshot.stacks[index].checked_add(snapshot.net_commitments[index])
                        != self.initial_stacks[index].checked_add(settlement.awards[index])
                {
                    return Err(ActionError::Invariant("settlement ledger does not balance"));
                }
            }
        } else {
            if snapshot.pot != net_total || snapshot.commitments != snapshot.net_commitments {
                return Err(ActionError::Invariant("pot disagrees with commitments"));
            }
            for index in 0..SEAT_COUNT {
                if snapshot.stacks[index].checked_add(snapshot.commitments[index])
                    != Some(self.initial_stacks[index])
                {
                    return Err(ActionError::Invariant("seat chips are not conserved"));
                }
            }
        }

        for index in 0..SEAT_COUNT {
            if snapshot.street_paid[index] > snapshot.commitments[index]
                || snapshot.last_acted_price[index].is_some_and(|price| price > snapshot.price)
            {
                return Err(ActionError::Invariant(
                    "street payments or faced price invalid",
                ));
            }
            if snapshot.pending[index]
                && (!snapshot.active[index] || snapshot.stacks[index] == Chips::ZERO)
            {
                return Err(ActionError::Invariant("ineligible pending responder"));
            }
        }
        if let Phase::Betting { actor } = snapshot.phase {
            let index = actor.index();
            if !snapshot.pending[index] || snapshot.active.iter().filter(|&&live| live).count() < 2
            {
                return Err(ActionError::Invariant("invalid betting actor"));
            }
            let actionable = (0..SEAT_COUNT)
                .filter(|&seat| snapshot.active[seat] && snapshot.stacks[seat] != Chips::ZERO)
                .count();
            for index in 0..SEAT_COUNT {
                if snapshot.active[index] && snapshot.stacks[index] != Chips::ZERO {
                    if snapshot.last_acted_price[index]
                        .is_some_and(|price| price != snapshot.street_paid[index])
                    {
                        return Err(ActionError::Invariant(
                            "last acted price disagrees with payment",
                        ));
                    }
                    let owes = snapshot.street_paid[index] < snapshot.price;
                    let needs_option = actionable > 1 && snapshot.last_acted_price[index].is_none();
                    if snapshot.pending[index] != (owes || needs_option) {
                        return Err(ActionError::Invariant("incorrect pending responders"));
                    }
                }
            }
            if actionable == 1 && snapshot.street_paid[index] == snapshot.price {
                return Err(ActionError::Invariant(
                    "no decision with one matched actionable seat",
                ));
            }
        } else if snapshot.pending.iter().any(|&pending| pending) {
            return Err(ActionError::Invariant(
                "non-betting phase has pending responders",
            ));
        }
        if let Phase::Chance { next_street } = snapshot.phase
            && snapshot.street.next() != Some(next_street)
        {
            return Err(ActionError::Invariant("invalid next chance street"));
        }
        if matches!(snapshot.phase, Phase::Showdown) && snapshot.street != Street::River {
            return Err(ActionError::Invariant("showdown requires complete board"));
        }
        Ok(())
    }

    fn next_sequence(&self) -> Result<u32, ActionError> {
        u32::try_from(self.snapshot.history.len()).map_err(|_| ActionError::Arithmetic)
    }

    fn finish_settlement(&mut self, deal: Option<&Deal>) -> Result<(), ActionError> {
        let sequence = self.next_sequence()?;
        let snapshot = &mut self.snapshot;
        let settlement = settle_ledger(
            SettlementInput {
                initial_stacks: self.initial_stacks,
                stacks: snapshot.stacks,
                commitments: snapshot.commitments,
                active: snapshot.active,
            },
            deal,
        )?;
        snapshot.stacks = settlement.final_stacks;
        snapshot.net_commitments = settlement.net_commitments;
        snapshot.pot = Chips::ZERO;
        snapshot.pending = [false; SEAT_COUNT];
        snapshot.history.push(PublicEvent::Settlement {
            sequence,
            settlement: Box::new(settlement.clone()),
        });
        snapshot.phase = Phase::Terminal {
            settlement: Box::new(settlement),
        };
        Ok(())
    }

    /// Set the next authoritative phase after an action or street reveal.
    /// No competing stacks means an unmatched sole actionable player still
    /// owes a passive response, but a matched player has no decision to make.
    fn advance_from(&mut self, anchor: Seat) -> Result<(), ActionError> {
        let snapshot = &mut self.snapshot;
        let live_count = snapshot.active.iter().filter(|&&live| live).count();
        if live_count == 0 {
            return Err(ActionError::Invariant("no live seat"));
        }
        if live_count == 1 {
            return self.finish_settlement(None);
        }

        let actionable: [bool; SEAT_COUNT] =
            std::array::from_fn(|i| snapshot.active[i] && snapshot.stacks[i] != Chips::ZERO);
        let actionable_count = actionable.iter().filter(|&&eligible| eligible).count();
        for (index, eligible) in actionable.into_iter().enumerate() {
            if !eligible {
                snapshot.pending[index] = false;
            } else if actionable_count <= 1 {
                snapshot.pending[index] = snapshot.street_paid[index] < snapshot.price;
            }
        }

        let actor = (1..=SEAT_COUNT)
            .map(|offset| Seat::ORDER[(anchor.index() + offset) % SEAT_COUNT])
            .find(|seat| snapshot.pending[seat.index()]);
        snapshot.phase = match actor {
            Some(actor) => Phase::Betting { actor },
            None => {
                if (0..SEAT_COUNT)
                    .any(|i| actionable[i] && snapshot.street_paid[i] < snapshot.price)
                {
                    return Err(ActionError::Invariant("round ended with unmatched player"));
                }
                match snapshot.street.next() {
                    Some(next_street) => Phase::Chance { next_street },
                    None => Phase::Showdown,
                }
            }
        };
        Ok(())
    }
}

/// Validate and apply the actor's exact betting choice to an owned successor.
/// The original state remains unchanged on success and on error.
pub fn apply(
    before: &PublicState,
    actor: Seat,
    action: Action,
) -> Result<PublicState, ActionError> {
    let mut next = before.clone();
    apply_action(&mut next.snapshot, actor, action)?;
    next.advance_from(actor)?;
    next.check_accounting()?;
    Ok(next)
}

/// Reveal exactly the next street from the bound deal, then open its round or
/// enter the next chance/showdown phase when all remaining stacks cannot act.
pub fn reveal_next(
    before: &PublicState,
    context: &HandContext,
) -> Result<PublicState, ActionError> {
    let Phase::Chance { next_street } = before.snapshot.phase else {
        return Err(if before.snapshot.phase.is_terminal() {
            ActionError::Terminal
        } else {
            ActionError::WrongPhase
        });
    };
    before.check_context(context)?;
    reveal_board(
        before,
        next_street,
        &context.deal().board()[..next_street.visible_count()],
    )
}

/// Replay a public reveal on an unbound hand without constructing a hidden
/// deal. It cannot change the board of a hand bound to a trusted deal.
pub fn reveal_public(
    before: &PublicState,
    street: Street,
    board: &[Card],
) -> Result<PublicState, ActionError> {
    if before.binding.is_some() {
        return Err(ActionError::ContextMismatch);
    }
    if before.snapshot.phase
        != (Phase::Chance {
            next_street: street,
        })
    {
        return Err(ActionError::WrongPhase);
    }
    if board.len() != street.visible_count()
        || !board.starts_with(&before.snapshot.board)
        || validate_unique(board).is_err()
    {
        return Err(ActionError::Invariant("invalid public reveal"));
    }
    reveal_board(before, street, board)
}

fn reveal_board(
    before: &PublicState,
    next_street: Street,
    board: &[Card],
) -> Result<PublicState, ActionError> {
    let sequence = before.next_sequence()?;
    let mut next = before.clone();
    let snapshot = &mut next.snapshot;
    snapshot.street = next_street;
    snapshot.board = board.to_vec();
    snapshot.street_paid = [Chips::ZERO; SEAT_COUNT];
    snapshot.price = Chips::ZERO;
    snapshot.last_full_increment = next.minimum_increment;
    snapshot.last_acted_price = [None; SEAT_COUNT];
    snapshot.pending =
        std::array::from_fn(|i| snapshot.active[i] && snapshot.stacks[i] != Chips::ZERO);
    snapshot.history.push(PublicEvent::Reveal {
        sequence,
        street: snapshot.street,
        board: snapshot.board.clone(),
    });
    next.advance_from(Seat::Btn)?;
    next.check_accounting()?;
    Ok(next)
}

/// Settle a contested showdown once, using the same private deal that supplied
/// all public board events.
pub fn settle(before: &PublicState, context: &HandContext) -> Result<PublicState, ActionError> {
    if before.snapshot.phase.is_terminal() {
        return Err(ActionError::Terminal);
    }
    if !matches!(before.snapshot.phase, Phase::Showdown) {
        return Err(ActionError::WrongPhase);
    }
    before.check_context(context)?;
    let mut next = before.clone();
    next.finish_settlement(Some(context.deal()))?;
    next.check_accounting()?;
    Ok(next)
}
